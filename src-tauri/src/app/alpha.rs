//! Alpha League Play and automatic save sync (#329) on the existing launch and
//! exit-watch lifecycle, behind the Play UI (#328) since #330. Builds without a
//! pinned season and account service stay inert; nothing changes for Standard.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Runtime, State};

use super::game::{AfterExit, Tracked};
use super::operations::{locked, Launcher, PROGRESS_EVENT};
use super::winapi::ProcessHandle;
use crate::account::companion::Companion;
use crate::account::whispers::Whispers;
use crate::account::{Account, AccountStatus, AlphaAccess};
use crate::alpha::sync::wire::Track;
use crate::alpha::sync::{random_hex, read_hint, AlphaSync, LeagueStatus};
use crate::alpha::{self, Refusal, ALPHA_PRODUCT, STANDARD_PRODUCT};
use crate::contract::{
    ErrorCode, LauncherError, OperationKind, Phase, ProductId, ProgressEvent, RunningGame,
    Versioned,
};
use crate::game::{launch, read_ahead};

/// How often a running Alpha game's session hint is read.
const HINT_POLL: Duration = Duration::from_secs(2);
/// How often pending uploads are retried and crash leftovers recovered.
const RETRY_POLL: Duration = Duration::from_secs(30);
/// How often the signed-in account's access is refreshed; well inside the 300 s
/// an `eligible` answer counts.
const ACCESS_POLL: Duration = Duration::from_secs(120);
/// How often the background loop notices a sign-in, sign-out, switch or expiry.
const ACCOUNT_POLL: Duration = Duration::from_secs(5);

pub(super) fn refused(r: Refusal) -> LauncherError {
    if let Some(reason) = r.settings_reason() {
        return LauncherError::new(
            ErrorCode::AlphaLoaderSettings,
            format!("{reason}: Alpha League refused: {r:?}"),
        );
    }
    let code = match &r {
        Refusal::GameBuildUnsupported(_) => ErrorCode::GameBuildUnsupported,
        Refusal::LoaderUnsupported(_) => ErrorCode::LoaderNotReady,
        Refusal::NotReady(_) => ErrorCode::ProductNotInstalled,
        Refusal::Io(_) => ErrorCode::Internal,
        Refusal::HeldExtensions(_) => ErrorCode::RecoveryRequired,
        Refusal::NotAlphaRelease(_)
        | Refusal::NotSameBuild(_)
        | Refusal::GlobalExtensions(_)
        | Refusal::UnapprovedFile(_)
        | Refusal::MissingFile(_) => ErrorCode::InventoryMismatch,
        Refusal::ConfigInvalid(_)
        | Refusal::DebugEnabled(_)
        | Refusal::ModExtensionsUnchecked(_)
        | Refusal::ModConfigUnsafe(_) => ErrorCode::AlphaLoaderSettings,
    };
    LauncherError::new(code, format!("Alpha League refused: {r:?}"))
}

fn signed_in(account: &Account) -> Result<String, LauncherError> {
    match account.status() {
        AccountStatus::SignedIn { account_id, .. } => Ok(account_id),
        AccountStatus::Unavailable => Err(LauncherError::new(
            ErrorCode::AccountUnavailable,
            "this build has no account service",
        )),
        _ => Err(LauncherError::new(ErrorCode::NotSignedIn, "not signed in")),
    }
}

impl Launcher {
    /// Alpha League Play: sign-in, readiness of the internal `pd2r-alpha` record,
    /// the Alpha game build, preflight (#326), the role, season and build, then
    /// recovery, upload, pull and an isolated profile, then D2RLoader with
    /// `-mod PD2RLeague` and a fresh `PD2R_ALPHA_RUN`. Never falls back to
    /// Standard. Errors: `not_signed_in`, `account_unavailable`, or another code.
    pub fn play_alpha<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        account: &Arc<Account>,
        sync: &Arc<AlphaSync>,
    ) -> Result<RunningGame, LauncherError> {
        if !sync.available() {
            return Err(LauncherError::new(
                ErrorCode::AccountUnavailable,
                "this launcher build cannot launch Alpha League",
            ));
        }
        let account_id = signed_in(account)?;
        // One Alpha launch at a time, from the first check to the exit watch.
        let Some(_launching) = sync.try_launch() else {
            return Err(LauncherError::new(
                ErrorCode::OperationInProgress,
                "Alpha League is already starting",
            ));
        };
        let product = ProductId(ALPHA_PRODUCT.to_owned());
        // First eligible Play provisions the hidden profile (#338), and a Play
        // wanting another distinct Alpha release updates it: the staged one a
        // build pins, or else the one derived from the verified Standard (#354),
        // which follows Standard's updates. A healthy Play on the wanted profile
        // reads no staging input and never reinstalls,
        // while a current record with a pending journal (e.g. a crash after
        // InstalledRecordCommitted before CleanedUp) recovers from its trusted
        // cached manifest without staging files.
        let pin = self.alpha_pin();
        // Unpinned: the derived release. If it cannot be derived, an installed
        // record plays as is (readiness refuses a stale one) and none provisions,
        // which reports why.
        let want = pin.or_else(|| self.derived_alpha().ok().map(|d| d.2));
        enum ProvisionAction {
            Current,
            RecoverCurrent,
            Provision,
        }
        let action = {
            let mut state = locked(&self.state)?;
            match state.installed_release(&product).cloned() {
                Some(r) if want.is_none() || Some(r.manifest_sha256) == want => {
                    let pending = state
                        .preferences()
                        .d2r_location
                        .clone()
                        .filter(|p| super::game::refuse_linked_root(p).is_ok())
                        .and_then(|d2r| {
                            self.releases
                                .installed(&mut state, &r)
                                .ok()
                                .map(|rel| (d2r, rel.manifest))
                        })
                        .is_some_and(|(d2r, m)| {
                            crate::install::journal::refuse_pending_journal(
                                &crate::install::plan::product_root(&d2r, &m),
                            )
                            .is_err()
                        });
                    if pending {
                        ProvisionAction::RecoverCurrent
                    } else {
                        ProvisionAction::Current
                    }
                }
                _ => ProvisionAction::Provision,
            }
        };
        match action {
            ProvisionAction::Current => {}
            ProvisionAction::RecoverCurrent => {
                self.recover_current_alpha(app, account, sync, &account_id)?;
            }
            ProvisionAction::Provision => {
                self.provision_alpha(app, pin, account, sync, &account_id)?;
            }
        }
        let _ = app.emit(
            PROGRESS_EVENT,
            Versioned::new(ProgressEvent {
                product_id: product.clone(),
                kind: OperationKind::Install,
                phase: Phase::Launching,
                boundary: None,
                bytes_done: None,
                bytes_total: None,
                files_done: None,
                files_total: None,
            }),
        );
        // Checked without the operation lock: preflight hashes and the network are slow.
        let (root, alpha_manifest) = self.alpha_ready(&product)?;
        let pin = sync.check_access(account, &account_id, &alpha_manifest.release_id)?;
        self.refuse_running_game(&root)?;
        let pulled = sync.pull(account, &account_id, &alpha_manifest.release_id, pin)?;
        let grant = account.launch_grant(&account_id);
        // Stopped with this game's exit watch, or dropped if it never starts (#400).
        let companion = Companion::start(Arc::clone(account), &account_id).ok();
        let mut handoff_env = launch::grant_env(grant, companion.as_ref());
        let run = random_hex()?;
        // The game's own marker says when it is in a game: only then does it
        // count as present (#405).
        let in_game = {
            let (launcher, root, run) = (Arc::clone(self), root.clone(), run.clone());
            let live = sync.save_folder().to_path_buf();
            move || {
                read_hint(&live, &run).is_some_and(|h| {
                    !h.left()
                        && launcher
                            .games_under(&root)
                            .is_ok_and(|g| g.iter().any(|p| p.pid == h.pid))
                })
            }
        };
        // Like the companion: without it the game says whispers are off.
        let whispers =
            Whispers::start(Arc::clone(account), &account_id, in_game, sync.whispers()).ok();
        if let Some(w) = &whispers {
            handoff_env.push((launch::CHAT_PIPE.to_owned(), w.name().to_owned()));
        }
        // Publication and spawn under the operation lock, like Play.
        let running = self.running();
        running.refuse_any()?;
        let a = self.assess(&product)?;
        if let Some(code) = a.readiness.play_refusal() {
            return Err(LauncherError::new(
                code,
                format!("not playable: {:?}", a.readiness),
            ));
        }
        let (Some(location), Some(installed)) = (a.location, a.installed) else {
            return Err(LauncherError::new(
                ErrorCode::ProductNotInstalled,
                "Alpha League is not installed",
            ));
        };
        if installed.manifest.release_id != alpha_manifest.release_id || location.path != root {
            return Err(LauncherError::new(
                ErrorCode::InvalidRequest,
                "the Alpha install changed; try again",
            ));
        }
        // The sync lock before the account's (#337): an upload holds sync, then
        // takes session to send; the reverse order here could deadlock with it.
        let handoff = sync.handoff();
        // The pull ran unlocked, so the account may have changed since (#330): the
        // profile is published and the game spawned only while the pulling account
        // is still signed in, and no sign-out or switch lands until both are done.
        let game = account.while_signed_in_as(&account_id, || {
            // Again under the lock, right before the save folder is replaced: a game
            // (or a Play in its loader hand-off) may have started since the pull.
            self.refuse_running_game(&root)?;
            // Global plugins and patches load with every mod: set them aside for
            // this game (#353), and put them back if it never starts.
            alpha::held::hold(&root).map_err(refused)?;
            let launched = (|| {
                // Only the still-authorized account may restore the loader's
                // per-file checks for Alpha, under the operation lock (ADR 0005).
                alpha::untrust_alpha(&root).map_err(refused)?;
                // The saved loader configuration again, strictly, right before launch.
                alpha::check_global(&root).map_err(refused)?;
                // Refuses if a capture or upload since the pull made it stale.
                handoff.publish(&pulled)?;
                let mut env = vec![(alpha::LEAGUE.run_env.to_owned(), run.clone())];
                env.extend(handoff_env.iter().cloned());
                launch::play_env(
                    &location,
                    &installed.manifest,
                    &a.readiness,
                    &*self.game,
                    &env,
                )
                .map_err(|e| match e.code {
                    ErrorCode::Internal => LauncherError::new(ErrorCode::GameRunning, e.message),
                    _ => e,
                })
            })();
            if launched.is_err() {
                self.restore_held(&root);
            }
            launched
        })?;
        drop(handoff);
        let alive = Arc::new(AtomicBool::new(true));
        let (launcher, d2r) = (Arc::clone(self), root.clone());
        let restore = Box::new(move || {
            // Operation lock first, then sync in `capture`: the app's lock order.
            let _op = launcher.running();
            launcher.restore_held(&d2r);
        });
        let after_exit = after_alpha_exit(
            Arc::clone(sync),
            Arc::clone(account),
            alive.clone(),
            restore,
        );
        let mut tracked = Tracked {
            product: product.clone(),
            started: Instant::now(),
            process: ProcessHandle::open(game.pid),
            read_ahead: None,
            after_exit: Some(after_exit),
            companion,
            whispers,
        };
        locked(&self.startup)?.remove(&product);
        let launcher = Arc::clone(self);
        tracked.read_ahead =
            read_ahead::start(location.path.clone(), installed.manifest, move |line| {
                launcher.log(&line);
            });
        self.watch_exit(app, location.path.clone(), Some(tracked));
        drop(running);
        self.watch_sessions(
            root,
            run,
            alive,
            Arc::clone(account),
            Arc::clone(sync),
            pulled.starters(),
        );
        Ok(game)
    }

    /// Puts back the global extensions an Alpha game had set aside (#353); a
    /// failure keeps the journal for the next try and is logged.
    pub(super) fn restore_held(&self, d2r: &Path) {
        if let Err(r) = alpha::held::restore(d2r) {
            self.log(&format!(
                "putting back global loader extensions failed: {r:?}"
            ));
        }
    }

    /// `game_running` while an exit watch runs for `root` (a Play may be in its loader
    /// hand-off with nothing listed yet) or a process runs under `root`. A listing
    /// failure refuses too.
    pub(super) fn refuse_running_game(&self, root: &Path) -> Result<(), LauncherError> {
        if self.watched(root).is_some() || !self.games_under(root)?.is_empty() {
            return Err(LauncherError::new(
                ErrorCode::GameRunning,
                "a game is running",
            ));
        }
        Ok(())
    }

    /// The Alpha install's root and manifest once readiness, the game build and
    /// preflight pass (an exact `PD2RLeague` trust entry aside, which Play removes).
    fn alpha_ready(
        &self,
        product: &ProductId,
    ) -> Result<(PathBuf, crate::catalog::ReleaseManifest), LauncherError> {
        let a = self.assess(product)?;
        if let Some(code) = a.readiness.play_refusal() {
            return Err(LauncherError::new(
                code,
                format!("not playable: {:?}", a.readiness),
            ));
        }
        let (Some(location), Some(installed)) = (a.location, a.installed) else {
            return Err(LauncherError::new(
                ErrorCode::ProductNotInstalled,
                "Alpha League is not installed",
            ));
        };
        if a.mod_missing {
            return Err(LauncherError::new(
                ErrorCode::ProductNotInstalled,
                "Alpha League is not installed",
            ));
        }
        let standard = {
            let mut state = locked(&self.state)?;
            let record = state
                .installed_release(&ProductId(STANDARD_PRODUCT.to_owned()))
                .cloned()
                .ok_or_else(|| {
                    LauncherError::new(ErrorCode::ProductNotInstalled, "Standard is not installed")
                })?;
            self.releases.installed(&mut state, &record)?
        };
        alpha::check_game_build(&location.path, &installed.manifest).map_err(refused)?;
        #[cfg(not(test))]
        let trusted = &alpha::ALPHA_LOADER;
        #[cfg(test)]
        let trusted = self.alpha_loader;
        alpha::play_preflight(
            &location.path,
            &installed.manifest,
            &standard.manifest,
            &a.readiness,
            &self.state,
            trusted,
        )
        .map_err(refused)?;
        Ok((location.path, installed.manifest))
    }

    /// An in-game hint retries starter registration while the first pair settles.
    /// While `alive`: a `left` hint of this run, from a game process now running
    /// under `root`, with a new generation, settles and uploads the save set. A
    /// rejoin before it settles abandons that capture.
    fn watch_sessions(
        self: &Arc<Self>,
        root: PathBuf,
        run: String,
        alive: Arc<AtomicBool>,
        account: Arc<Account>,
        sync: Arc<AlphaSync>,
        mut starters: crate::alpha::sync::Starters,
    ) {
        let launcher = Arc::clone(self);
        std::thread::spawn(move || {
            let live = sync.save_folder().to_path_buf();
            let mut latest = 0;
            let mut captured = None;
            let mut registered = None;

            while alive.load(Ordering::SeqCst) {
                std::thread::sleep(HINT_POLL);
                let Some(h) = read_hint(&live, &run) else {
                    continue;
                };
                if h.generation < latest || !alive.load(Ordering::SeqCst) {
                    continue;
                }
                latest = h.generation;
                if !h.left() {
                    if registered != Some(h.generation) {
                        let current = || {
                            alive.load(Ordering::SeqCst)
                                && launcher
                                    .games_under(&root)
                                    .is_ok_and(|g| g.iter().any(|p| p.pid == h.pid))
                                && read_hint(&live, &run).as_ref() == Some(&h)
                        };
                        if current()
                            && matches!(sync.capture_starter(&mut starters, &current), Ok(true))
                        {
                            registered = Some(h.generation);
                            sync.flush(&account);
                        }
                    }
                    continue;
                }
                if !launcher
                    .games_under(&root)
                    .is_ok_and(|g| g.iter().any(|p| p.pid == h.pid))
                {
                    continue;
                }
                // A departure can precede even two identical reads of the old
                // files. Remember the bytes we checked, never just the generation.
                let Ok(files) = crate::alpha::sync::saves::fingerprint(&live) else {
                    continue;
                };
                let key = (h, files);
                if captured.as_ref() == Some(&key) {
                    continue;
                }
                // A late stash write while the other mode settles invalidates
                // the whole read. Recheck the marker last in case of rejoin.
                let still = || {
                    crate::alpha::sync::saves::fingerprint(&live).is_ok_and(|f| f == key.1)
                        && launcher
                            .games_under(&root)
                            .is_ok_and(|g| g.iter().any(|p| p.pid == key.0.pid))
                        && alive.load(Ordering::SeqCst)
                        && read_hint(&live, &run).as_ref() == Some(&key.0)
                };
                if matches!(sync.capture(Some(&still)), Ok(true)) {
                    captured = Some(key);
                    sync.flush(&account);
                    sync.refresh_access(&account);
                }
            }
        });
    }

    /// Background loop, until exit: on startup and every
    /// [`PUBLIC_POLL`](crate::alpha::sync::PUBLIC_POLL) (longer after a
    /// `Retry-After`), fetches the public board without credentials, signed in or
    /// not, whatever the Play mode. On sign-in, an account switch and every
    /// [`ACCESS_POLL`], refreshes the signed-in account's access (no launch
    /// needed, never a prompt); clears it at once on sign-out, a switch or
    /// expiry. Every [`RETRY_POLL`], with no game under the selected root and no
    /// exit watch running, recovers what a crash or tray quit left and uploads
    /// due progress of the signed-in account.
    pub fn run_alpha_sync(self: &Arc<Self>, account: Arc<Account>, sync: Arc<AlphaSync>) {
        if !sync.available() {
            return;
        }
        let launcher = Arc::clone(self);
        std::thread::spawn(move || {
            let (mut seen, mut next_refresh, mut next_retry, mut next_public) =
                (None, Instant::now(), Instant::now(), Instant::now());
            loop {
                if Instant::now() >= next_public {
                    next_public = Instant::now() + sync.refresh_public(&account);
                }
                let me = signed_in(&account).ok();
                sync.forget_unless(me.as_deref());
                if me != seen {
                    seen.clone_from(&me);
                    next_refresh = Instant::now();
                }
                if me.is_some() && Instant::now() >= next_refresh {
                    sync.refresh_access(&account);
                    next_refresh = Instant::now() + ACCESS_POLL;
                }
                if Instant::now() >= next_retry {
                    launcher.recover_idle_alpha(&sync, me.as_deref());
                    if me.is_some() {
                        sync.flush(&account);
                    }
                    next_retry = Instant::now() + RETRY_POLL;
                }
                std::thread::sleep(ACCOUNT_POLL);
            }
        });
    }

    /// The background loop's recovery pass, only with no game running. Holds the
    /// operation lock, so it never waits for the sync lock (#413).
    fn recover_idle_alpha(&self, sync: &AlphaSync, me: Option<&str>) {
        let _running = self.running();
        let root = locked(&self.state)
            .ok()
            .and_then(|s| s.preferences().d2r_location.clone());
        if let Some(d2r) = root.filter(|r| self.refuse_running_game(r).is_ok()) {
            // Unlogged: a lasting failure would log every poll;
            // startup and Standard Play report it.
            let _ = alpha::held::restore(&d2r);
            sync.try_recover(me);
        }
    }
}

/// What the exit watch runs for an Alpha game: always stops its departure
/// watcher; puts back held global extensions (`restore`), then settles and queues
/// only once the game is known gone (`exited`). A failed watch can't tell, so the
/// background loop does both once nothing runs. The upload it returns runs once the
/// game counts as closed (#419): a Play meanwhile waits for it on the sync lock,
/// and pulls only with an empty outbox.
fn after_alpha_exit(
    sync: Arc<AlphaSync>,
    account: Arc<Account>,
    alive: Arc<AtomicBool>,
    restore: Box<dyn FnOnce() + Send>,
) -> AfterExit {
    Box::new(move |exited| {
        alive.store(false, Ordering::SeqCst);
        if !exited {
            return None;
        }
        restore();
        // Process exit is the final departure: settle, queue, upload.
        let _ = sync.capture(None);
        Some(Box::new(move || {
            sync.flush(&account);
            sync.refresh_access(&account);
        }))
    })
}

/// `get_alpha_league_status`: local only, no network,
/// no access check; another account sees no progress. The public board is the
/// same for everyone, signed out included.
#[tauri::command]
pub async fn get_alpha_league_status(
    launcher: State<'_, Arc<Launcher>>,
    account: State<'_, Arc<Account>>,
    sync: State<'_, Arc<AlphaSync>>,
) -> Result<Versioned<LeagueStatus>, LauncherError> {
    let (launcher, account, sync) = (
        Arc::clone(&launcher),
        Arc::clone(&account),
        Arc::clone(&sync),
    );
    // Off the main thread: it reads the outbox from disk.
    tauri::async_runtime::spawn_blocking(move || {
        let me = signed_in(&account).ok();
        let mut status = sync.status(me.as_deref());
        if let LeagueStatus::Available {
            update_available, ..
        } = &mut status
        {
            *update_available = Some(launcher.alpha_update_available());
        }
        Versioned::new(status)
    })
    .await
    .map_err(|e| LauncherError::new(ErrorCode::Internal, e.to_string()))
}

/// `get_alpha_access`: the Alpha Tester role check, which also feeds the
/// eligibility cache: only `eligible` for the signed-in account sets it. Never
/// signs the player out for not being eligible or for an outage.
#[tauri::command]
pub async fn get_alpha_access(
    account: State<'_, Arc<Account>>,
    sync: State<'_, Arc<AlphaSync>>,
) -> Result<Versioned<AlphaAccess>, LauncherError> {
    let (account, sync) = (Arc::clone(&account), Arc::clone(&sync));
    tauri::async_runtime::spawn_blocking(move || {
        let me = signed_in(&account).ok();
        let access = account.alpha_access();
        // Anything but `eligible`, an outage included, clears the cache.
        sync.note_access(me.as_deref(), matches!(access, AlphaAccess::Eligible));
        Versioned::new(access)
    })
    .await
    .map_err(|e| LauncherError::new(ErrorCode::Internal, e.to_string()))
}

/// `play_alpha`: see [`Launcher::play_alpha`].
#[tauri::command]
pub async fn play_alpha<R: Runtime>(
    app: AppHandle<R>,
    launcher: State<'_, Arc<Launcher>>,
    account: State<'_, Arc<Account>>,
    sync: State<'_, Arc<AlphaSync>>,
) -> Result<Versioned<RunningGame>, LauncherError> {
    let (launcher, account, sync) = (
        Arc::clone(&launcher),
        Arc::clone(&account),
        Arc::clone(&sync),
    );
    tauri::async_runtime::spawn_blocking(move || launcher.play_alpha(&app, &account, &sync))
        .await
        .map_err(|e| LauncherError::new(ErrorCode::Internal, e.to_string()))?
        .map(Versioned::new)
}

/// `update_alpha`: see [`Launcher::update_alpha`].
#[tauri::command]
pub async fn update_alpha<R: Runtime>(
    app: AppHandle<R>,
    launcher: State<'_, Arc<Launcher>>,
    account: State<'_, Arc<Account>>,
    sync: State<'_, Arc<AlphaSync>>,
) -> Result<Versioned<super::alpha_install::AlphaUpdateResult>, LauncherError> {
    let (launcher, account, sync) = (
        Arc::clone(&launcher),
        Arc::clone(&account),
        Arc::clone(&sync),
    );
    tauri::async_runtime::spawn_blocking(move || launcher.update_alpha(&app, &account, &sync))
        .await
        .map_err(|e| LauncherError::new(ErrorCode::Internal, e.to_string()))?
        .map(Versioned::new)
}

impl Launcher {
    /// Challenge progress, only as the signed-in account and only for this build's
    /// season and the installed Alpha release; anything else is refused.
    pub(super) fn alpha_challenges(
        &self,
        account: &Account,
        sync: &AlphaSync,
    ) -> Result<Track, LauncherError> {
        sync.season()?;
        let me = signed_in(account)?;
        let build = locked(&self.state)?
            .installed_release(&ProductId(ALPHA_PRODUCT.to_owned()))
            .map(|r| r.release_id.clone())
            .ok_or_else(|| {
                LauncherError::new(
                    ErrorCode::ProductNotInstalled,
                    "Alpha League is not installed",
                )
            })?;
        sync.challenges(account, &me, &build)
    }
}

/// `get_alpha_challenges`: see [`Launcher::alpha_challenges`].
#[tauri::command]
pub async fn get_alpha_challenges(
    launcher: State<'_, Arc<Launcher>>,
    account: State<'_, Arc<Account>>,
    sync: State<'_, Arc<AlphaSync>>,
) -> Result<Versioned<Track>, LauncherError> {
    let (launcher, account, sync) = (
        Arc::clone(&launcher),
        Arc::clone(&account),
        Arc::clone(&sync),
    );
    tauri::async_runtime::spawn_blocking(move || launcher.alpha_challenges(&account, &sync))
        .await
        .map_err(|e| LauncherError::new(ErrorCode::Internal, e.to_string()))?
        .map(Versioned::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::tests::Memory;

    #[test]
    fn a_failed_exit_watch_still_stops_the_departure_watcher() {
        let dir = tempfile::tempdir().unwrap();
        let sync = Arc::new(AlphaSync::new(
            dir.path().join("data"),
            dir.path().join("live"),
            Some("s1".into()),
            Box::new(|| {}),
            Box::new(|_| {}),
        ));
        let account = Arc::new(Account::new(
            None,
            Box::new(Memory::signed_in("a", "rt-a")),
            Box::new(Memory::default()),
            Box::new(|_| Ok(())),
        ));
        for exited in [false, true] {
            let alive = Arc::new(AtomicBool::new(true));
            after_alpha_exit(
                Arc::clone(&sync),
                Arc::clone(&account),
                alive.clone(),
                Box::new(|| {}),
            )(exited);
            assert!(!alive.load(Ordering::SeqCst), "exited: {exited}");
        }
    }
}

#[cfg(test)]
#[path = "alpha_play_tests.rs"]
mod play_tests;
