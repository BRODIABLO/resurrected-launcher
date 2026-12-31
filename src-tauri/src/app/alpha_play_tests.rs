//! App-level Alpha League play (#330): verified Alpha and Standard install records
//! in one disposable root and state store, the loopback league mock, a fake game
//! host, and the real `Launcher::play_alpha` path from readiness and preflight to
//! publish, spawn, departure and exit. The only substitutes are the injected game
//! host and fixture loader bytes; no real game, loader, service or account.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::sync::Mutex;

use tauri::test::{mock_app, MockRuntime};

use super::*;
use crate::account::grant::tests::{device, grant, no_looks};
use crate::account::AccountStatus;
use crate::alpha::sync::tests::{session, World};
use crate::alpha::tests::{playable, snapshot, trusted, Install};
use crate::app::{Desktop, Release, Releases};
use crate::catalog::ReleaseManifest;
use crate::contract::Sha256Digest;
use crate::install::download::Downloader;
use crate::install::extract::SevenZip;
use crate::install::preflight::SystemHost;
use crate::state::{InstalledRelease, Preferences, StateStore};

/// A pid no process can have, so the exit watch follows the root listing only.
const PID: u32 = u32::MAX - 1;

type Env = Vec<(String, String)>;
type Spawned = (PathBuf, Vec<String>, Env);

/// Processes, versions and spawning in memory: D2R 3.4.95032 and loader 1.4.0-beta.
#[derive(Clone, Default)]
struct Host {
    processes: Arc<Mutex<Vec<RunningGame>>>,
    spawned: Arc<Mutex<Vec<Spawned>>>,
    /// Every spawn fails, as if the loader could not start.
    fail_spawn: Arc<AtomicBool>,
    /// The environment each failed spawn was given.
    refused: Arc<Mutex<Vec<Env>>>,
}

impl crate::game::GameHost for Host {
    fn battle_net_install_locations(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    fn processes(&self) -> io::Result<Vec<RunningGame>> {
        Ok(self.processes.lock().unwrap().clone())
    }
    fn product_version(&self, file: &Path) -> io::Result<Option<String>> {
        let version = if file.ends_with("D2R.exe") {
            "3.4.95032"
        } else {
            "1.4.0-beta"
        };
        Ok(file.is_file().then(|| version.to_owned()))
    }
    /// Standard Play; an Alpha spawn without its run id fails the env checks.
    fn spawn(&self, exe: &Path, args: &[String], dir: &Path) -> io::Result<u32> {
        self.spawn_env(exe, args, dir, &[])
    }
    fn spawn_env(
        &self,
        exe: &Path,
        args: &[String],
        _: &Path,
        env: &[(String, String)],
    ) -> io::Result<u32> {
        if self.fail_spawn.load(Ordering::SeqCst) {
            self.refused.lock().unwrap().push(env.to_vec());
            return Err(io::Error::other("the loader could not start"));
        }
        self.spawned
            .lock()
            .unwrap()
            .push((exe.to_owned(), args.to_vec(), env.to_vec()));
        self.processes.lock().unwrap().push(RunningGame {
            pid: PID,
            image: exe.to_owned(),
            since: 1_700_000_000,
        });
        Ok(PID)
    }
}

struct NoDesktop;

impl Desktop for NoDesktop {
    fn pick_folder(&self) -> Option<PathBuf> {
        None
    }
    fn open_link(&self, _: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn open_folder(&self, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn show_in_folder(&self, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn pick_save_file(&self, _: &str) -> Option<PathBuf> {
        None
    }
    fn saved_games(&self) -> io::Result<PathBuf> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn run_value(&self) -> io::Result<Option<String>> {
        Ok(None)
    }
    fn set_run_value(&self, _: Option<&str>) -> io::Result<()> {
        Ok(())
    }
}

/// Product id of Era of Destruction, which has no use for a grant yet (#437).
const EOD: &str = "project-09";

/// The installed manifests; nothing newer is published.
struct Installed(Vec<ReleaseManifest>);

impl Installed {
    fn find(&self, f: impl Fn(&ReleaseManifest) -> bool) -> Result<Release, LauncherError> {
        self.0
            .iter()
            .find(|m| f(m))
            .map(|m| Release {
                manifest: m.clone(),
                sha256: Sha256Digest::from_bytes([7; 32]).unwrap(),
            })
            .ok_or_else(|| LauncherError::new(ErrorCode::MetadataInvalid, "offline"))
    }
}

impl Releases for Installed {
    fn recommended(&self, _: &mut StateStore, p: &ProductId) -> Result<Release, LauncherError> {
        self.find(|m| &m.product_id == p)
    }
    /// The cached manifest when present (checked against the record's SHA-256,
    /// like `CachedReleases`), else the fixture's two manifests.
    fn installed(
        &self,
        state: &mut StateStore,
        r: &InstalledRelease,
    ) -> Result<Release, LauncherError> {
        if let Some(c) = state.cached(&crate::catalog::manifest_identity(
            &r.product_id,
            &r.release_id,
        )) {
            if c.sha256 == r.manifest_sha256 {
                return Ok(Release {
                    manifest: ReleaseManifest::parse(&c.bytes)?,
                    sha256: c.sha256,
                });
            }
            return Err(LauncherError::new(
                ErrorCode::MetadataInvalid,
                format!(
                    "cached manifest {} does not match installed record",
                    r.release_id
                ),
            ));
        }
        self.find(|m| m.product_id == r.product_id && m.release_id == r.release_id)
    }
}

struct Rig {
    world: World,
    root: PathBuf,
    _install: (tempfile::TempDir, tempfile::TempDir),
    launcher: Arc<Launcher>,
    account: Arc<Account>,
    sync: Arc<AlphaSync>,
    host: Host,
    app: tauri::App<MockRuntime>,
}

fn rig() -> Rig {
    rig_with(Downloader::new())
}

/// [`rig`] whose launcher downloads with `downloader`.
fn rig_with(downloader: Downloader) -> Rig {
    let Install {
        _dir,
        _state_dir,
        root,
        alpha,
        standard,
        state,
    } = playable();
    let world = World::new();
    world.league.lock().unwrap().build = Some(alpha.release_id.clone());
    let mut state = state.into_inner().unwrap();
    state
        .set_preferences(Preferences {
            d2r_location: Some(root.clone()),
            ..Preferences::default()
        })
        .unwrap();
    let host = Host::default();
    let seven_zip = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/7zip/7za.exe");
    let mut eod = standard.clone();
    eod.product_id = ProductId(EOD.into());
    let mut launcher = Launcher::new(
        state,
        Box::new(Installed(vec![alpha, standard, eod])),
        downloader,
        SevenZip::bundled(&seven_zip).unwrap(),
        Box::new(SystemHost),
        Box::new(host.clone()),
        Box::new(NoDesktop),
    );
    launcher.recovered.store(true, Ordering::SeqCst);
    launcher.handoff_grace = Duration::from_millis(50);
    launcher.alpha_loader = Box::leak(Box::new(trusted()));
    Rig {
        sync: Arc::new(world.sync()),
        account: Arc::new(world.account("a")),
        world,
        root,
        _install: (_dir, _state_dir),
        launcher: Arc::new(launcher),
        host,
        app: mock_app(),
    }
}

impl Rig {
    fn play(&self) -> Result<RunningGame, LauncherError> {
        self.launcher
            .play_alpha(self.app.handle(), &self.account, &self.sync)
    }

    fn standard(&self) -> (BTreeMap<PathBuf, Vec<u8>>, Option<InstalledRelease>) {
        let record = locked(&self.launcher.state)
            .unwrap()
            .installed_release(&ProductId(STANDARD_PRODUCT.into()))
            .cloned();
        (snapshot(&self.root.join("mods/PD2Resurrected")), record)
    }

    /// A's progress is uploaded and its receipt stored; the exit upload runs
    /// after the game counts as closed (#419).
    fn committed(&self) -> bool {
        matches!(
            self.sync.status(Some("a")),
            crate::alpha::sync::LeagueStatus::Available {
                sync: crate::alpha::sync::SyncState::Committed { .. },
                ..
            }
        )
    }

    fn launches(&self) -> usize {
        ["softcore", "hardcore"]
            .iter()
            .map(|m| {
                self.world
                    .mock
                    .hits(&format!("/v1/projects/pd2r/seasons/s1/{m}/launch"))
                    .len()
            })
            .sum()
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn first_game_registers_once_before_departure_and_reloads_progress() {
    let r = rig();
    r.play().unwrap();
    let live = r.world.live();
    let run = r.host.spawned.lock().unwrap()[0].2[0].1.clone();
    let hint = |generation, state: &str| {
        fs::write(live.join("pd2r-session.json"), format!(
            r#"{{"version":1,"run":"{run}","pid":{PID},"generation":{generation},"state":"{state}"}}"#
        )).unwrap();
    };
    let revisions = || r.world.server("a", "softcore").len();
    let fresh = session(1);
    r.world.play(&fresh[..1]);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(r
        .world
        .mock
        .hits("/v1/projects/pd2r/market/sync")
        .is_empty());
    hint(1, "in-game");
    std::thread::sleep(Duration::from_millis(2300));
    assert_eq!(revisions(), 1, "no unpaired starter");
    // The in-game marker, and only it, makes the launcher sync whispers (#405).
    let syncs = r.world.mock.hits("/v1/projects/pd2r/market/sync");
    assert_eq!(syncs[0].body["in_game"], true);
    assert_eq!(syncs[0].auth.as_deref(), Some("Bearer at-a"));
    r.world.play(&fresh[1..]);
    wait_until("fresh registration while still in game", || {
        revisions() == 2
    });
    let progressed = session(41);
    r.world.play(&progressed);
    std::thread::sleep(Duration::from_millis(2300));
    assert_eq!(revisions(), 2, "ordinary autosaves stay local");
    hint(2, "left");
    wait_until("first Save and Exit", || revisions() == 3);
    assert_eq!(r.host.processes.lock().unwrap()[0].pid, PID);
    r.host.processes.lock().unwrap().clear();
    wait_until("exit", || {
        r.launcher.exit_watches.lock().unwrap().is_empty()
    });
    r.play().unwrap();
    for (name, bytes) in progressed {
        assert_eq!(fs::read(live.join(name)).unwrap(), bytes);
    }
    assert_eq!(revisions(), 3);
    r.host.processes.lock().unwrap().clear();
    wait_until("second exit", || {
        r.launcher.exit_watches.lock().unwrap().is_empty()
    });
}

#[test]
fn alpha_play_spawns_the_isolated_profile_and_syncs_on_departure_and_exit() {
    let r = rig();
    let standard = r.standard();
    assert!(standard.1.is_some(), "Standard is installed");

    let game = r.play().unwrap();
    assert_eq!(game.pid, PID);
    // The automatic pull ran as the signed-in account for both modes.
    assert_eq!(r.launches(), 2);
    let spawned = r.host.spawned.lock().unwrap().clone();
    assert_eq!(spawned.len(), 1, "one game, never a Standard fallback");
    let (exe, args, env) = &spawned[0];
    assert_eq!(exe, &r.root.join("D2RLoader.exe"));
    assert_eq!(args, &["-mod", ALPHA_FOLDER_NAME]);
    assert_eq!(env.len(), 4);
    assert_eq!(env[0].0, "PD2R_ALPHA_RUN");
    assert_eq!(env[1], (GRANT.into(), no_looks(&device(0))));
    assert_eq!(env[2].0, PIPE);
    assert_eq!(env[3].0, CHAT);
    let run = env[0].1.clone();
    assert!(run.len() == 32 && run.bytes().all(|b| b.is_ascii_hexdigit()));
    // A second Alpha Play while this one runs is refused and spawns nothing.
    assert_eq!(r.play().unwrap_err().code, ErrorCode::GameRunning);
    assert_eq!(r.host.spawned.lock().unwrap().len(), 1);

    // Save and Exit: the game's departure hint of this run uploads the save set.
    let live = r.world.live();
    r.world.play(&session(1));
    let hint = |generation: u32| {
        let text = format!(
            r#"{{"version":1,"run":"{run}","pid":{PID},"generation":{generation},"state":"left"}}"#
        );
        fs::write(live.join("pd2r-session.json"), text).unwrap();
    };
    hint(1);
    wait_until("the departure upload", || {
        r.world.server("a", "softcore").len() == 2
    });

    // Process exit is the final departure.
    r.world.play(&session(2));
    r.host.processes.lock().unwrap().clear();
    wait_until("the exit upload", || {
        r.world.server("a", "softcore").len() == 3
    });
    wait_until("the receipt", || r.committed());
    assert!(r.launcher.exit_watches.lock().unwrap().is_empty());
    assert_eq!(r.standard(), standard, "Standard untouched");
    assert!(r.world.server("a", "hardcore").len() == 1);
}

const ALPHA_FOLDER_NAME: &str = crate::alpha::ALPHA_FOLDER;

const GLOBAL_CONFIG: &str = "d2rloader/config/d2rloader.toml";

impl Rig {
    fn set_global(&self, text: &str) {
        fs::write(self.root.join(GLOBAL_CONFIG), text).unwrap();
    }
    fn global(&self) -> String {
        fs::read_to_string(self.root.join(GLOBAL_CONFIG)).unwrap()
    }
}

/// #347: "Always allow this mod" for PD2RLeague would let a changed plugin load
/// unchecked, so an authorized Alpha Play removes that one entry and launches; a
/// clean profile is never written.
#[test]
fn alpha_play_drops_only_the_alpha_trust_entry_and_launches() {
    let r = rig();
    let clean = r.global();
    r.play().unwrap();
    assert_eq!(r.global(), clean, "nothing to remove: no write");

    let r = rig();
    r.set_global(
        "# mine\r\n[d2rloader.advanced]\r\ntrusted_mods = [\"PD2Resurrected\", \"PD2RLeague\"]\r\n",
    );
    r.play().unwrap();
    assert_eq!(
        r.global(),
        "# mine\r\n[d2rloader.advanced]\r\ntrusted_mods = [\"PD2Resurrected\"]\r\n"
    );
    assert_eq!(r.host.spawned.lock().unwrap().len(), 1);
}

/// Every refused Alpha Play leaves the global configuration as it was and starts
/// nothing: signed out, a running game, an unapproved plugin, or trust the launcher
/// never removes.
#[test]
fn a_refused_alpha_play_never_touches_the_global_trust() {
    let trusts = "[d2rloader.advanced]\ntrusted_mods = [\"PD2RLeague\"]\n";
    for case in ["signed out", "running", "unapproved", "wildcard", "variant"] {
        let r = rig();
        let text = match case {
            "wildcard" => "[d2rloader.advanced]\ntrusted_mods = [\"PD2RLeague\", \"*\"]\n",
            "variant" => "[d2rloader.advanced]\ntrusted_mods = [\"PD2RLeague. \"]\n",
            _ => trusts,
        };
        r.set_global(text);
        match case {
            "signed out" => {
                r.account.sign_out().unwrap();
            }
            "running" => r.host.processes.lock().unwrap().push(RunningGame {
                pid: 7,
                image: r.root.join("D2R.exe"),
                since: 1,
            }),
            "unapproved" => {
                fs::write(
                    r.root
                        .join("mods/PD2RLeague/d2rloader/plugins/unapproved.dll"),
                    b"changed",
                )
                .unwrap();
            }
            _ => {}
        }
        assert!(r.play().is_err(), "{case}");
        assert_eq!(r.global(), text, "{case}");
        assert!(r.host.spawned.lock().unwrap().is_empty(), "{case}");
    }
}

#[test]
fn signed_out_alpha_play_asks_for_a_sign_in_and_touches_nothing() {
    let r = rig();
    r.account.sign_out().unwrap();
    let before = snapshot(r.world.dir.path());
    assert_eq!(r.play().unwrap_err().code, ErrorCode::NotSignedIn);
    assert_eq!(r.launches(), 0);
    assert!(r.host.spawned.lock().unwrap().is_empty());
    assert_eq!(snapshot(r.world.dir.path()), before);
}

/// #330 comment 7793485021: the pull runs outside the operation lock; an account
/// that signs out or switches meanwhile gets nothing published or launched.
#[test]
fn an_account_change_during_the_pull_publishes_and_launches_nothing() {
    for switch in [false, true] {
        let r = rig();
        // A's earlier session, committed and live, so there is a profile to protect.
        r.play().unwrap();
        r.world.play(&session(1));
        r.host.processes.lock().unwrap().clear();
        wait_until("the first session", || {
            r.world.server("a", "softcore").len() == 2 && r.committed()
        });
        r.host.spawned.lock().unwrap().clear();

        let original = "[d2rloader.advanced]\ntrusted_mods = ['PD2RLeague']\n";
        r.set_global(original);
        let (entered, release) = r.world.hold("/v1/projects/pd2r/seasons/s1/hardcore/launch");
        let play = {
            let (launcher, account, sync) = (r.launcher.clone(), r.account.clone(), r.sync.clone());
            let app = r.app.handle().clone();
            std::thread::spawn(move || launcher.play_alpha(&app, &account, &sync))
        };
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        // Everything on disk as the pull leaves it, A's pending and live files included.
        let disk = snapshot(r.world.dir.path());
        r.account.sign_out().unwrap();
        if switch {
            r.account.sign_in().unwrap();
            assert_eq!(
                r.account.status(),
                AccountStatus::SignedIn {
                    account_id: "b".into(),
                    display_name: None
                }
            );
        }
        release.send(()).unwrap();
        let e = play.join().unwrap().unwrap_err();
        assert_eq!(e.code, ErrorCode::NotSignedIn, "switch: {switch}");
        assert!(
            r.host.spawned.lock().unwrap().is_empty(),
            "nothing launched"
        );
        assert_eq!(r.global(), original, "a stale login cannot change trust");
        assert_eq!(snapshot(r.world.dir.path()), disk, "nothing published");
        assert!(r.world.server("b", "softcore").is_empty(), "B never pulled");
    }
}

impl Rig {
    /// A's first session, played, exited and committed (server revision 2).
    fn first_session(&self) {
        self.play().unwrap();
        self.world.play(&session(1));
        self.host.processes.lock().unwrap().clear();
        wait_until("the first session", || {
            self.world.server("a", "softcore").len() == 2 && self.committed()
        });
        self.host.spawned.lock().unwrap().clear();
    }

    fn play_in_background(&self) -> std::thread::JoinHandle<Result<RunningGame, LauncherError>> {
        let (launcher, account, sync) = (
            self.launcher.clone(),
            self.account.clone(),
            self.sync.clone(),
        );
        let app = self.app.handle().clone();
        std::thread::spawn(move || launcher.play_alpha(&app, &account, &sync))
    }
}

/// #419: the game counts as closed once its last progress is queued, not once it is
/// uploaded. A Play during that upload waits for it and starts on what it committed.
#[test]
fn a_game_counts_as_closed_while_its_progress_still_uploads() {
    use tauri::Listener;
    let r = rig();
    r.play().unwrap();
    let (announced, state_event) = std::sync::mpsc::channel();
    r.app.listen_any(crate::app::STATE_EVENT, move |_| {
        let _ = announced.send(());
    });
    r.world.play(&session(1));
    let (sending, release) = r
        .world
        .hold("/v1/projects/pd2r/seasons/s1/softcore/snapshot");
    r.host.processes.lock().unwrap().clear();
    sending.recv_timeout(Duration::from_secs(30)).unwrap();
    state_event.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(r.launcher.exit_watches.lock().unwrap().is_empty());
    r.launcher.refuse_running_game(&r.root).unwrap();
    assert_eq!(r.world.server("a", "softcore").len(), 1, "still uploading");

    let launches = r.launches();
    let play = r.play_in_background();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(r.launches(), launches, "nothing pulled before the upload");
    release.send(()).unwrap();
    play.join().unwrap().unwrap();
    assert_eq!(r.world.server("a", "softcore").len(), 2, "uploaded once");
    for (name, bytes) in session(1) {
        assert_eq!(fs::read(r.world.live().join(name)).unwrap(), bytes);
    }
    r.end_game();
}

/// #413: while an upload or pull holds the sync lock, the background pass returns
/// and frees the operation lock; the next pass captures what was left.
#[test]
fn the_background_pass_skips_a_held_sync_lock() {
    let r = rig();
    r.first_session();
    r.world.play(&session(2));
    let outbox = r.world.dir.path().join("data").join("outbox");
    let pending = || fs::read_dir(&outbox).map_or(0, |d| d.count());
    let held = r.sync.handoff();
    let (done, passed) = std::sync::mpsc::channel();
    let (launcher, sync) = (r.launcher.clone(), r.sync.clone());
    std::thread::spawn(move || {
        launcher.recover_idle_alpha(&sync, Some("a"));
        let _ = done.send(());
    });
    assert_eq!(passed.recv_timeout(Duration::from_secs(10)), Ok(()));
    drop(r.launcher.running());
    assert_eq!(pending(), 0, "skipped");
    drop(held);
    r.launcher.recover_idle_alpha(&r.sync, Some("a"));
    assert_eq!(pending(), 1, "captured by the next pass");
}

/// #337: an upload in flight (holding the sync lock, about to need the session)
/// while a new Play reaches its handoff never deadlocks: the Play waits for sync
/// before any account lock, so a sign-out lands at once. Signed in, the upload
/// that committed after the pull makes the pulled bytes stale and the Play
/// refuses; nothing is overwritten and the next Play gets the new progress.
#[test]
fn an_upload_overlapping_the_handoff_neither_deadlocks_nor_publishes_stale_bytes() {
    for sign_out in [true, false] {
        let r = rig();
        r.first_session();
        let (pulled, release_pull) = r.world.hold("/v1/projects/pd2r/seasons/s1/hardcore/launch");
        let play = r.play_in_background();
        pulled.recv_timeout(Duration::from_secs(30)).unwrap();
        // After the pull: the game's late save is captured and starts uploading.
        r.world.play(&session(2));
        r.sync.capture(None).unwrap();
        let (sending, release_put) = r
            .world
            .hold("/v1/projects/pd2r/seasons/s1/softcore/snapshot");
        let flush = {
            let (sync, account) = (r.sync.clone(), r.account.clone());
            std::thread::spawn(move || sync.flush(&account))
        };
        sending.recv_timeout(Duration::from_secs(30)).unwrap();
        release_pull.send(()).unwrap();
        // Let the Play reach the handoff and wait there on the upload's sync lock.
        std::thread::sleep(Duration::from_millis(300));
        if sign_out {
            let (done, signed_out) = std::sync::mpsc::channel();
            let account = r.account.clone();
            std::thread::spawn(move || done.send(account.sign_out().is_ok()).unwrap());
            let landed = signed_out.recv_timeout(Duration::from_secs(10));
            release_put.send(()).unwrap();
            assert_eq!(landed, Ok(true), "the sign-out never waits on the handoff");
        } else {
            release_put.send(()).unwrap();
        }
        assert!(!flush.join().unwrap(), "the upload committed");
        assert_eq!(r.world.server("a", "softcore").len(), 3);
        let live = snapshot(&r.world.live());
        let e = play.join().unwrap().unwrap_err();
        let want = if sign_out {
            ErrorCode::NotSignedIn
        } else {
            ErrorCode::AccountUnavailable
        };
        assert_eq!(e.code, want, "sign_out: {sign_out}");
        assert!(
            r.host.spawned.lock().unwrap().is_empty(),
            "nothing launched"
        );
        assert_eq!(snapshot(&r.world.live()), live, "nothing published");
        if !sign_out {
            // The retry pulls the committed revision: the late save is what plays.
            r.play().unwrap();
            assert_eq!(snapshot(&r.world.live()), live);
        }
    }
}

/// #337: a save written after the pull and never captured (an exit capture
/// still settling) is not overwritten by the pulled bytes: the handoff settles
/// it under the lock, finds it pending and refuses until it uploads.
#[test]
fn a_late_local_save_after_the_pull_is_never_overwritten() {
    let r = rig();
    r.first_session();
    let (pulled, release) = r.world.hold("/v1/projects/pd2r/seasons/s1/hardcore/launch");
    let play = r.play_in_background();
    pulled.recv_timeout(Duration::from_secs(30)).unwrap();
    r.world.play(&session(2));
    let live = snapshot(&r.world.live());
    release.send(()).unwrap();
    let e = play.join().unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::AccountUnavailable);
    assert!(
        r.host.spawned.lock().unwrap().is_empty(),
        "nothing launched"
    );
    assert_eq!(snapshot(&r.world.live()), live, "the late save stays");
    // The next Play uploads it first, then plays it.
    r.play().unwrap();
    assert_eq!(r.world.server("a", "softcore").len(), 3);
    assert_eq!(snapshot(&r.world.live()), live);
}

/// Calls `cmd` the way the webview does, through the registered handler and the
/// capability ACL, with this rig's launcher, account and sync managed.
fn invoke(
    launcher: &Arc<Launcher>,
    account: &Arc<Account>,
    sync: &Arc<AlphaSync>,
    cmd: &str,
) -> Result<serde_json::Value, serde_json::Value> {
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::test::{get_ipc_response, mock_builder, INVOKE_KEY};
    use tauri::webview::InvokeRequest;
    use tauri::Manager;
    let app = mock_builder()
        .invoke_handler(crate::app::invoke_handler())
        .build(tauri::generate_context!())
        .unwrap();
    app.manage(Arc::clone(launcher));
    app.manage(Arc::clone(account));
    app.manage(Arc::clone(sync));
    let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    get_ipc_response(
        &webview,
        InvokeRequest {
            cmd: cmd.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: InvokeBody::default(),
            headers: Default::default(),
            invoke_key: INVOKE_KEY.to_string(),
        },
    )
    .map(|b| b.deserialize::<serde_json::Value>().unwrap()["data"].clone())
}

#[test]
fn the_alpha_commands_are_registered_and_allowed() {
    let r = rig();
    let call = |cmd| invoke(&r.launcher, &r.account, &r.sync, cmd);
    // The public board needs no account; this account's eligibility is unknown.
    r.sync.refresh_public(&r.account);
    let status = call("get_alpha_league_status").unwrap();
    assert_eq!(status["state"], "available");
    assert_eq!(status["season"], "s1");
    assert_eq!(status["account_id"], "a");
    assert_eq!(status["eligible_until"], serde_json::Value::Null);
    assert_eq!(status["public_standings"]["season"], "s1");
    // get_alpha_access is the noting role check: eligible sets the cache.
    assert_eq!(call("get_alpha_access").unwrap()["status"], "eligible");
    assert!(call("get_alpha_league_status").unwrap()["eligible_until"].is_u64());
    // Signed out: the board stays, eligibility goes, Alpha Play asks for a sign-in.
    r.account.sign_out().unwrap();
    r.sync.forget_unless(None);
    let status = call("get_alpha_league_status").unwrap();
    assert_eq!(status["account_id"], serde_json::Value::Null);
    assert_eq!(status["eligible_until"], serde_json::Value::Null);
    assert_eq!(status["public_standings"]["season"], "s1");
    assert_eq!(call("play_alpha").unwrap_err()["code"], "not_signed_in");
    assert_eq!(call("update_alpha").unwrap_err()["code"], "not_signed_in");
    assert!(r.host.spawned.lock().unwrap().is_empty());

    // A build without a pinned season is inert: unavailable, and Play/Update refuse
    // before any account, network or disk step.
    let inert = Arc::new(AlphaSync::new(
        r.world.dir.path().join("inert"),
        r.world.dir.path().join("inert-live"),
        None,
        Box::new(|| {}),
        Box::new(|_| {}),
    ));
    let call = |cmd| invoke(&r.launcher, &r.account, &inert, cmd);
    assert_eq!(
        call("get_alpha_league_status").unwrap(),
        serde_json::json!({"state": "unavailable"})
    );
    assert_eq!(
        call("play_alpha").unwrap_err()["code"],
        "account_unavailable"
    );
    assert_eq!(
        call("update_alpha").unwrap_err()["code"],
        "account_unavailable"
    );
    assert!(!r.world.dir.path().join("inert").exists());
}

/// #338: turns the rig into a Standard-only install whose private staging inputs
/// hold the Alpha profile, pinned for this launcher. Returns the pin.
fn stage(r: &Rig) -> Sha256Digest {
    stage_as(r, None)
}

/// [`stage`]; with `update`, the installed Alpha stays and the staged manifest is
/// that profile as release `update`, which the league then serves.
fn stage_as(r: &Rig, update: Option<&str>) -> Sha256Digest {
    use sha2::{Digest, Sha256};
    let hex = |b: &[u8]| -> String {
        Sha256::digest(b)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect()
    };
    let staging = r.sync.staging_dir();
    fs::create_dir_all(&staging).unwrap();
    let archive = staging.join(super::super::alpha_install::STAGED_ARCHIVE);
    // The real stager's layout (PD2R tools/alpha_stage.py, package_release.write_7z):
    // `7z a` run in the folder's parent, so `PD2RLeague/` is the archive's one top folder.
    let exe = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/7zip/7za.exe");
    let ok = std::process::Command::new(exe)
        .current_dir(r.root.join("mods"))
        .args(["a", "-t7z", "-bso0", "-bsp0"])
        .arg(&archive)
        .arg(ALPHA_FOLDER_NAME)
        .status()
        .unwrap()
        .success();
    assert!(ok, "7-Zip packed the fixture");
    let bytes = fs::read(&archive).unwrap();
    let mut manifest = crate::alpha::tests::staged_manifest(bytes.len() as u64, &hex(&bytes));
    if let Some(id) = update {
        let mut m: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
        m["release_id"] = id.into();
        manifest = serde_json::to_vec(&m).unwrap();
        r.world.league.lock().unwrap().build = Some(id.into());
    } else {
        fs::remove_dir_all(r.root.join("mods").join(ALPHA_FOLDER_NAME)).unwrap();
        locked(&r.launcher.state)
            .unwrap()
            .remove_installed(&ProductId(ALPHA_PRODUCT.into()))
            .unwrap();
    }
    fs::write(
        staging.join(super::super::alpha_install::STAGED_MANIFEST),
        &manifest,
    )
    .unwrap();
    let pin: Sha256Digest = hex(&manifest).parse().unwrap();
    *r.launcher.alpha_manifest.lock().unwrap() = Some(pin);
    pin
}

impl Rig {
    fn alpha_record(&self) -> Option<InstalledRelease> {
        locked(&self.launcher.state)
            .unwrap()
            .installed_release(&ProductId(ALPHA_PRODUCT.into()))
            .cloned()
    }

    /// Nothing of Alpha was written: no folder, no record, Standard as before.
    fn untouched(&self, standard: &(BTreeMap<PathBuf, Vec<u8>>, Option<InstalledRelease>)) {
        assert!(!self.root.join("mods").join(ALPHA_FOLDER_NAME).exists());
        assert!(self.alpha_record().is_none());
        assert_eq!(&self.standard(), standard, "Standard untouched");
        assert!(self.host.spawned.lock().unwrap().is_empty());
    }

    fn end_game(&self) {
        self.host.processes.lock().unwrap().clear();
        wait_until("the exit watch", || {
            self.launcher.exit_watches.lock().unwrap().is_empty()
        });
    }
}

#[test]
fn first_alpha_play_provisions_from_standard_only_and_never_reinstalls() {
    let r = rig();
    let pin = stage(&r);
    let standard = r.standard();
    r.play().unwrap();
    let record = r.alpha_record().expect("Alpha provisioned");
    assert!(record.verified);
    assert_eq!(record.manifest_sha256, pin);
    assert_eq!(record.d2r_location.as_deref(), Some(r.root.as_path()));
    assert_eq!(r.host.spawned.lock().unwrap().len(), 1);
    assert_eq!(r.standard(), standard, "Standard untouched");
    r.end_game();

    // Repeated Play: no staged inputs are needed, nothing is reinstalled.
    fs::remove_dir_all(r.sync.staging_dir()).unwrap();
    r.play().unwrap();
    assert_eq!(r.alpha_record(), Some(record));
    assert_eq!(r.host.spawned.lock().unwrap().len(), 2);
    r.end_game();
}

#[test]
fn an_unpinned_build_without_a_cached_standard_manifest_provisions_nothing() {
    let r = rig();
    let standard = r.standard();
    locked(&r.launcher.state)
        .unwrap()
        .remove_installed(&ProductId(ALPHA_PRODUCT.into()))
        .unwrap();
    fs::remove_dir_all(r.root.join("mods").join(ALPHA_FOLDER_NAME)).unwrap();
    assert_eq!(r.play().unwrap_err().code, ErrorCode::ProductNotInstalled);
    r.untouched(&standard);
    assert_eq!(r.launches(), 0);
}

#[test]
fn tampered_or_missing_staging_inputs_refuse_before_any_write() {
    for case in ["manifest", "archive", "missing"] {
        let r = rig();
        stage(&r);
        let standard = r.standard();
        let staging = r.sync.staging_dir();
        let code = match case {
            "manifest" => {
                let p = staging.join("manifest.json");
                let mut b = fs::read(&p).unwrap();
                b.push(b' ');
                fs::write(p, b).unwrap();
                ErrorCode::VerificationFailed
            }
            "archive" => {
                let p = staging.join("archive.7z");
                let mut b = fs::read(&p).unwrap();
                let last = b.len() - 1;
                b[last] ^= 1;
                fs::write(p, b).unwrap();
                ErrorCode::VerificationFailed
            }
            _ => {
                fs::remove_file(staging.join("archive.7z")).unwrap();
                ErrorCode::ProductNotInstalled
            }
        };
        let err = r.play().unwrap_err();
        assert_eq!(err.code, code, "{case}: {err:?}");
        r.untouched(&standard);
        assert_eq!(r.launches(), 0, "{case}");
    }
}

#[test]
fn a_denied_account_or_a_running_game_provisions_nothing() {
    for case in ["denied", "running"] {
        let r = rig();
        stage(&r);
        let standard = r.standard();
        match case {
            "denied" => r.world.league.lock().unwrap().build = Some("another".into()),
            _ => r.host.processes.lock().unwrap().push(RunningGame {
                pid: 7,
                image: r.root.join("D2R.exe"),
                since: 1,
            }),
        }
        let err = r.play().unwrap_err();
        if case == "running" {
            assert_eq!(err.code, ErrorCode::GameRunning);
        }
        r.untouched(&standard);
    }
}

#[test]
fn an_operation_on_standard_blocks_provisioning() {
    let r = rig();
    stage(&r);
    let standard = r.standard();
    r.launcher.running().ops.insert(
        ProductId(STANDARD_PRODUCT.into()),
        (
            Arc::new(AtomicBool::new(false)),
            crate::contract::OperationKind::Repair,
        ),
    );
    assert_eq!(r.play().unwrap_err().code, ErrorCode::OperationInProgress);
    r.untouched(&standard);
}

/// A provisioning interrupted mid-activation (a simulated crash leaves the
/// hidden product's journal) is recovered by the next eligible Play, which then
/// installs; Standard stays untouched throughout.
#[test]
fn an_interrupted_provisioning_is_recovered_on_the_next_play() {
    use crate::contract::{Boundary, FailAt, FaultPoint, OperationKind};
    use crate::install::ops::{self, Env};
    use crate::install::plan::Request;
    let r = rig();
    let pin = stage(&r);
    let standard = r.standard();
    let staging = r.sync.staging_dir();
    let bytes = fs::read(staging.join("manifest.json")).unwrap();
    let manifest = ReleaseManifest::parse(&bytes).unwrap();
    let downloader = Downloader::local(staging.join("archive.7z"));
    let cancel = AtomicBool::new(false);
    let crash = FailAt {
        boundary: Boundary::StagedMovedToLive,
        point: FaultPoint::BeforeStep,
    };
    let env = Env {
        downloader: &downloader,
        seven_zip: &r.launcher.seven_zip,
        state: &r.launcher.state,
        host: &SystemHost,
        injector: &crash,
        cancel: &cancel,
    };
    let req = Request {
        kind: OperationKind::Install,
        d2r: &r.root,
        release: &manifest,
        release_sha256: pin,
        installed: None,
        earlier: &[],
        consent_clean_install: false,
    };
    assert!(ops::run(&env, &req).is_err(), "the simulated crash");
    assert!(r.alpha_record().is_none());
    assert_eq!(r.standard(), standard);

    r.play().unwrap();
    assert!(r.alpha_record().is_some_and(|a| a.verified));
    assert_eq!(r.standard(), standard, "Standard untouched");
    r.end_game();
}

/// Standard can't start an operation or recovery while Alpha is provisioning:
/// provisioning reads Standard's install (#338).
#[test]
fn alpha_provisioning_blocks_standard_operations() {
    let r = rig();
    let standard = ProductId(STANDARD_PRODUCT.into());
    assert!(r.launcher.running().refuse(&standard).is_ok());
    r.launcher.running().ops.insert(
        ProductId(ALPHA_PRODUCT.into()),
        (
            Arc::new(AtomicBool::new(false)),
            crate::contract::OperationKind::Install,
        ),
    );
    let err = r.launcher.running().refuse(&standard).unwrap_err();
    assert_eq!(err.code, ErrorCode::OperationInProgress);
}

/// A build pinning another Alpha release updates the installed profile from the
/// staged inputs with the ordinary transaction, also after an interrupted
/// update; later Plays need no staging input.
#[test]
fn a_new_pin_updates_the_installed_alpha_and_recovers_an_interrupted_update() {
    use crate::contract::{Boundary, FailAt, FaultPoint, OperationKind};
    use crate::install::ops::{self, Env};
    use crate::install::plan::Request;
    let r = rig();
    let old = r.alpha_record().expect("the rig installs Alpha");
    let pin = stage_as(&r, Some("pd2r-alpha-0.4.0-alpha.2"));
    let standard = r.standard();
    let staging = r.sync.staging_dir();
    let bytes = fs::read(staging.join("manifest.json")).unwrap();
    let manifest = ReleaseManifest::parse(&bytes).unwrap();
    let installed = {
        let mut state = locked(&r.launcher.state).unwrap();
        r.launcher
            .releases
            .installed(&mut state, &old)
            .unwrap()
            .manifest
    };
    locked(&r.launcher.state)
        .unwrap()
        .put_cached(
            &crate::catalog::manifest_identity(&manifest.product_id, &manifest.release_id),
            &bytes,
        )
        .unwrap();
    let downloader = Downloader::local(staging.join("archive.7z"));
    let cancel = AtomicBool::new(false);
    let crash = FailAt {
        boundary: Boundary::StagedMovedToLive,
        point: FaultPoint::BeforeStep,
    };
    let env = Env {
        downloader: &downloader,
        seven_zip: &r.launcher.seven_zip,
        state: &r.launcher.state,
        host: &SystemHost,
        injector: &crash,
        cancel: &cancel,
    };
    let req = Request {
        kind: OperationKind::Update,
        d2r: &r.root,
        release: &manifest,
        release_sha256: pin,
        installed: Some(&installed),
        earlier: &[],
        consent_clean_install: false,
    };
    assert!(ops::run(&env, &req).is_err(), "the simulated crash");
    assert_eq!(r.alpha_record().map(|a| a.release_id), Some(old.release_id));

    r.play().unwrap();
    let record = r.alpha_record().expect("Alpha updated");
    assert!(record.verified);
    assert_eq!(record.manifest_sha256, pin);
    assert_eq!(record.release_id, "pd2r-alpha-0.4.0-alpha.2");
    assert_eq!(r.standard(), standard, "Standard untouched");
    r.end_game();

    fs::remove_dir_all(&staging).unwrap();
    r.play().unwrap();
    assert_eq!(r.alpha_record(), Some(record));
    r.end_game();
}

/// #338: a crash after `InstalledRecordCommitted` and before `CleanedUp` leaves
/// the pinned record current with an open journal. An ineligible retry leaves
/// the journal alone; the first authorized Play detects the pending journal,
/// finishes cleanup from the trusted cached manifest even with staging files
/// and archive removed, and launches; the next Play reuses the healthy install.
#[test]
fn a_crash_before_cleaned_up_is_recovered_without_staging_files() {
    use crate::contract::{Boundary, FailAt, FaultPoint, OperationKind};
    use crate::install::journal::refuse_pending_journal;
    use crate::install::ops::{self, Env};
    use crate::install::plan::{self, Request};
    let r = rig();
    let pin = stage(&r);
    let standard = r.standard();
    let staging = r.sync.staging_dir();
    let bytes = fs::read(staging.join("manifest.json")).unwrap();
    let manifest = ReleaseManifest::parse(&bytes).unwrap();
    locked(&r.launcher.state)
        .unwrap()
        .put_cached(
            &crate::catalog::manifest_identity(&manifest.product_id, &manifest.release_id),
            &bytes,
        )
        .unwrap();
    let downloader = Downloader::local(staging.join("archive.7z"));
    let cancel = AtomicBool::new(false);
    let crash = FailAt {
        boundary: Boundary::CleanedUp,
        point: FaultPoint::BeforeStep,
    };
    let env = Env {
        downloader: &downloader,
        seven_zip: &r.launcher.seven_zip,
        state: &r.launcher.state,
        host: &SystemHost,
        injector: &crash,
        cancel: &cancel,
    };
    let req = Request {
        kind: OperationKind::Install,
        d2r: &r.root,
        release: &manifest,
        release_sha256: pin,
        installed: None,
        earlier: &[],
        consent_clean_install: false,
    };
    assert!(ops::run(&env, &req).is_err(), "crash before CleanedUp");
    let rec = r
        .alpha_record()
        .expect("InstalledRecordCommitted already wrote the pinned record");
    assert!(rec.verified);
    assert_eq!(rec.manifest_sha256, pin);
    let alpha_root = plan::product_root(&r.root, &manifest);
    assert!(
        refuse_pending_journal(&alpha_root).is_err(),
        "journal remains open"
    );

    // Staging files (manifest and archive) are gone before retry.
    fs::remove_dir_all(&staging).unwrap();

    // An ineligible Play never recovers or touches disk.
    r.world.league.lock().unwrap().build = Some("another".into());
    assert!(r.play().is_err());
    assert!(
        refuse_pending_journal(&alpha_root).is_err(),
        "ineligible Play left the journal alone"
    );
    assert!(r.host.spawned.lock().unwrap().is_empty());

    // First authorized retry recovers cleanup from the trusted cache and launches.
    r.world.league.lock().unwrap().build = Some(manifest.release_id.clone());
    r.play().unwrap();
    assert!(
        refuse_pending_journal(&alpha_root).is_ok(),
        "journal closed by recovery"
    );
    assert_eq!(r.alpha_record(), Some(rec.clone()));
    assert_eq!(r.host.spawned.lock().unwrap().len(), 1);
    assert_eq!(r.standard(), standard, "Standard untouched");
    r.end_game();

    // Next Play immediately reuses the healthy current install without staging.
    r.play().unwrap();
    assert_eq!(r.alpha_record(), Some(rec));
    assert_eq!(r.host.spawned.lock().unwrap().len(), 2);
    r.end_game();
}

/// #338: if the selected D2R root, Standard release or signed-in account
/// changes while `check_access` is in flight, the recheck under the operation
/// reservation refuses before any recovery, cache or disk write, leaving both
/// roots untouched.
#[test]
fn delayed_auth_with_changed_target_leaves_roots_untouched() {
    use crate::catalog::manifest_identity;
    let other_std_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures/catalog/valid/release-manifest.json");
    let mut other_std: serde_json::Value =
        serde_json::from_slice(&fs::read(other_std_path).unwrap()).unwrap();
    other_std["release_id"] = serde_json::json!("pd2r-0.9.9-other");
    other_std["display_version"] = serde_json::json!("0.9.9 other");
    let other_std_bytes = serde_json::to_vec(&other_std).unwrap();

    // 1. D2R location switched during check_access (even to another valid root).
    {
        let r = rig();
        stage(&r);
        let other = playable();
        fs::remove_dir_all(other.root.join("mods").join(ALPHA_FOLDER_NAME)).unwrap();
        let root_a_before = snapshot(&r.root);
        let root_b_before = snapshot(&other.root);
        let (entered, release) = r.world.hold("/v1/projects/pd2r/access");
        let play = r.play_in_background();
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        {
            let mut state = locked(&r.launcher.state).unwrap();
            let mut std_b = state
                .installed_release(&ProductId(STANDARD_PRODUCT.into()))
                .cloned()
                .unwrap();
            std_b.d2r_location = Some(other.root.clone());
            state.mark_installed(std_b).unwrap();
            state
                .set_preferences(Preferences {
                    d2r_location: Some(other.root.clone()),
                    ..Preferences::default()
                })
                .unwrap();
        }
        release.send(()).unwrap();
        let err = play.join().unwrap().unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{err:?}");
        assert_eq!(snapshot(&r.root), root_a_before, "old root untouched");
        assert_eq!(snapshot(&other.root), root_b_before, "new root untouched");
        assert!(r.alpha_record().is_none(), "no Alpha at new root");
        locked(&r.launcher.state)
            .unwrap()
            .set_preferences(Preferences {
                d2r_location: Some(r.root.clone()),
                ..Preferences::default()
            })
            .unwrap();
        assert!(r.alpha_record().is_none(), "no Alpha at old root");
        assert!(locked(&r.launcher.state)
            .unwrap()
            .cached_identities("manifest/pd2r-alpha/")
            .is_empty());
        assert!(r.host.spawned.lock().unwrap().is_empty());
    }

    // 2. Standard release changed to a mismatched build during check_access.
    {
        let r = rig();
        stage(&r);
        let root_before = snapshot(&r.root);
        let (entered, release) = r.world.hold("/v1/projects/pd2r/access");
        let play = r.play_in_background();
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        {
            let mut state = locked(&r.launcher.state).unwrap();
            let std_id = ProductId(STANDARD_PRODUCT.into());
            let sha = state
                .put_cached(
                    &manifest_identity(&std_id, "pd2r-0.9.9-other"),
                    &other_std_bytes,
                )
                .unwrap();
            state
                .mark_installed(InstalledRelease {
                    product_id: std_id,
                    release_id: "pd2r-0.9.9-other".into(),
                    display_version: "0.9.9 other".into(),
                    manifest_sha256: sha,
                    installed_at: 0,
                    verified: true,
                    packed_archive: None,
                    d2r_location: Some(r.root.clone()),
                })
                .unwrap();
        }
        release.send(()).unwrap();
        let err = play.join().unwrap().unwrap_err();
        assert_eq!(err.code, ErrorCode::InventoryMismatch, "{err:?}");
        assert_eq!(snapshot(&r.root), root_before, "root untouched");
        assert!(r.alpha_record().is_none());
        assert!(locked(&r.launcher.state)
            .unwrap()
            .cached_identities("manifest/pd2r-alpha/")
            .is_empty());
        assert!(r.host.spawned.lock().unwrap().is_empty());
    }

    // 3. Account signed out during check_access.
    {
        let r = rig();
        stage(&r);
        let root_before = snapshot(&r.root);
        let (entered, release) = r.world.hold("/v1/projects/pd2r/access");
        let play = r.play_in_background();
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        r.account.sign_out().unwrap();
        release.send(()).unwrap();
        let err = play.join().unwrap().unwrap_err();
        assert_eq!(err.code, ErrorCode::NotSignedIn, "{err:?}");
        assert_eq!(snapshot(&r.root), root_before, "root untouched");
        assert!(r.alpha_record().is_none());
        assert!(locked(&r.launcher.state)
            .unwrap()
            .cached_identities("manifest/pd2r-alpha/")
            .is_empty());
        assert!(r.host.spawned.lock().unwrap().is_empty());
    }
}

/// #338: re-pinning the same `release_id` with a different manifest SHA-256, or
/// staging a manifest that mismatches Standard, refuses before any cache write
/// and preserves the live installed manifest's cached bytes.
#[test]
fn same_release_id_repin_and_mismatched_standard_preserve_live_cache() {
    use sha2::{Digest, Sha256};
    let r = rig();
    let pin1 = stage(&r);
    let standard = r.standard();
    r.play().unwrap();
    r.end_game();

    let record1 = r.alpha_record().expect("Alpha provisioned");
    let identity = crate::catalog::manifest_identity(&record1.product_id, &record1.release_id);
    let orig_cached = locked(&r.launcher.state)
        .unwrap()
        .cached(&identity)
        .expect("Alpha manifest cached");
    assert_eq!(orig_cached.sha256, pin1);
    let alpha_before = snapshot(&r.root.join("mods").join(ALPHA_FOLDER_NAME));
    let staging = r.sync.staging_dir();

    let write_and_pin = |bytes: &[u8]| -> Sha256Digest {
        fs::write(
            staging.join(super::super::alpha_install::STAGED_MANIFEST),
            bytes,
        )
        .unwrap();
        let hex: String = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let pin: Sha256Digest = hex.parse().unwrap();
        *r.launcher.alpha_manifest.lock().unwrap() = Some(pin);
        pin
    };

    // 1. Same release_id re-pinned with different manifest bytes/SHA.
    let mut repin_json: serde_json::Value = serde_json::from_slice(&orig_cached.bytes).unwrap();
    repin_json["release_notes"] = serde_json::json!("repinned same release id");
    let repin_bytes = serde_json::to_vec(&repin_json).unwrap();
    let pin2 = write_and_pin(&repin_bytes);
    assert_ne!(pin2, pin1);
    let err = r.play().unwrap_err();
    assert_eq!(err.code, ErrorCode::ReleaseChanged, "{err:?}");
    assert_eq!(
        locked(&r.launcher.state).unwrap().cached(&identity),
        Some(orig_cached.clone()),
        "original cached manifest bytes preserved under repin"
    );
    assert_eq!(r.alpha_record(), Some(record1.clone()));
    assert_eq!(
        snapshot(&r.root.join("mods").join(ALPHA_FOLDER_NAME)),
        alpha_before
    );
    assert_eq!(r.standard(), standard);
    assert_eq!(r.host.spawned.lock().unwrap().len(), 1);

    // 2. Mismatched Standard refusal (same release_id and distinct release_id).
    let mut mismatch = repin_json;
    mismatch["display_version"] = serde_json::json!("9.9.9");
    write_and_pin(&serde_json::to_vec(&mismatch).unwrap());
    let err = r.play().unwrap_err();
    assert_eq!(err.code, ErrorCode::InventoryMismatch, "{err:?}");
    assert_eq!(
        locked(&r.launcher.state).unwrap().cached(&identity),
        Some(orig_cached.clone()),
        "original cached bytes preserved under same-id mismatched Standard"
    );
    assert_eq!(r.alpha_record(), Some(record1.clone()));

    mismatch["release_id"] = serde_json::json!("pd2r-alpha-0.9.9-other");
    write_and_pin(&serde_json::to_vec(&mismatch).unwrap());
    let err = r.play().unwrap_err();
    assert_eq!(err.code, ErrorCode::InventoryMismatch, "{err:?}");
    assert_eq!(
        locked(&r.launcher.state).unwrap().cached(&identity),
        Some(orig_cached),
        "original cached bytes preserved under distinct-id mismatched Standard"
    );
    assert!(locked(&r.launcher.state)
        .unwrap()
        .cached(&crate::catalog::manifest_identity(
            &record1.product_id,
            "pd2r-alpha-0.9.9-other"
        ))
        .is_none());
    assert_eq!(r.alpha_record(), Some(record1.clone()));
    assert_eq!(r.standard(), standard);

    // Restoring the original pin still plays immediately without staging inputs.
    *r.launcher.alpha_manifest.lock().unwrap() = Some(pin1);
    fs::remove_dir_all(&staging).unwrap();
    r.play().unwrap();
    assert_eq!(r.alpha_record(), Some(record1));
    assert_eq!(r.host.spawned.lock().unwrap().len(), 2);
    r.end_game();
}

/// Private Standard staging (#340): the inputs of [`stage_standard`].
struct Staged {
    pin: Sha256Digest,
    alpha_pin: Sha256Digest,
    dir: PathBuf,
    record: InstalledRelease,
}

fn sha_hex(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

/// Stages the matching Alpha ([`stage`]) and the rig's Standard as private
/// inputs in the launcher data folder, then removes Standard's folder and record
/// so the D2R folder is clean.
fn stage_standard(r: &Rig) -> Staged {
    use crate::alpha::STANDARD_FOLDER;
    let alpha_pin = stage(r);
    let dir = r
        ._install
        .1
        .path()
        .join(super::super::private_stage::STAGING_DIR);
    fs::create_dir_all(&dir).unwrap();
    let mods = r.root.join("mods");
    // Not a release file: the player's own plugin stays out of the archive.
    fs::remove_file(mods.join("PD2Resurrected/d2rloader/plugins/player.dll")).unwrap();
    let archive = dir.join("archive.7z");
    let exe = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/7zip/7za.exe");
    let ok = std::process::Command::new(exe)
        .current_dir(&mods)
        .args(["a", "-t7z", "-bso0", "-bsp0"])
        .arg(&archive)
        .arg(STANDARD_FOLDER)
        .status()
        .unwrap()
        .success();
    assert!(ok, "7-Zip packed the fixture");
    let bytes = fs::read(&archive).unwrap();
    let manifest = crate::alpha::tests::staged_manifest_of(
        STANDARD_FOLDER,
        bytes.len() as u64,
        &sha_hex(&bytes),
    );
    fs::write(dir.join("manifest.json"), &manifest).unwrap();
    fs::remove_dir_all(mods.join(STANDARD_FOLDER)).unwrap();
    let product = ProductId(STANDARD_PRODUCT.into());
    let mut state = locked(&r.launcher.state).unwrap();
    let record = state.installed_release(&product).cloned().unwrap();
    state.remove_installed(&product).unwrap();
    Staged {
        pin: sha_hex(&manifest).parse().unwrap(),
        alpha_pin,
        dir,
        record,
    }
}

impl Rig {
    fn stage_private(&self, s: &Staged) -> Result<String, LauncherError> {
        self.launcher
            .stage_private_standard(s.pin, s.alpha_pin, &s.dir, &self.sync.staging_dir())
    }

    fn standard_record(&self) -> Option<InstalledRelease> {
        locked(&self.launcher.state)
            .unwrap()
            .installed_release(&ProductId(STANDARD_PRODUCT.into()))
            .cloned()
    }

    /// Nothing of Standard was installed: no folder, no record.
    fn clean(&self) {
        assert!(!self.root.join("mods/PD2Resurrected").exists());
        assert!(self.standard_record().is_none());
        assert!(self.alpha_record().is_none());
    }
}

/// #350: a fresh private Standard stage of a release flagged `save_breaking` with
/// a declared save format, as PD2R 0.9.0 is, installs with no acknowledgement.
#[test]
fn a_private_stage_installs_a_release_flagged_save_breaking() {
    let r = rig();
    let mut s = stage_standard(&r);
    let path = s.dir.join("manifest.json");
    let mut m: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    m["saves"]["save_breaking"] = serde_json::json!(true);
    m["saves"]["incompatibility_notice"] = serde_json::json!("Older characters may not load.");
    m["saves"]["save_format_version"] = serde_json::json!(2);
    let bytes = serde_json::to_vec_pretty(&m).unwrap();
    fs::write(&path, &bytes).unwrap();
    s.pin = sha_hex(&bytes).parse().unwrap();
    assert!(ReleaseManifest::parse(&bytes)
        .unwrap()
        .saves
        .incompatibility_notice
        .is_some());
    r.clean();

    let release = r.stage_private(&s).unwrap();
    let record = r.standard_record().expect("Standard staged");
    assert!(record.verified);
    assert_eq!(
        (record.release_id, record.manifest_sha256),
        (release, s.pin)
    );
}

#[test]
fn a_private_stage_installs_standard_that_the_launcher_reads_and_alpha_provisions_from() {
    let r = rig();
    let s = stage_standard(&r);
    r.clean();
    let release = r.stage_private(&s).unwrap();
    let record = r.standard_record().expect("Standard staged");
    assert!(record.verified);
    assert_eq!(record.release_id, release);
    assert_eq!(record.manifest_sha256, s.pin);
    assert_eq!(record.d2r_location.as_deref(), Some(r.root.as_path()));
    assert!(r.alpha_record().is_none(), "Alpha waits for Play");

    // After a restart the production resolver reads the record from the cache.
    let mut reopened = StateStore::open(r._install.1.path());
    let installed = crate::app::CachedReleases::default()
        .installed(&mut reopened, &record)
        .unwrap();
    assert_eq!(installed.sha256, s.pin);
    assert_eq!(installed.manifest.release_id, release);

    // Repeated use changes nothing.
    let standard = r.standard();
    assert_eq!(r.stage_private(&s).unwrap(), release);
    assert_eq!(r.standard(), standard);

    // The matching Alpha comes from the existing Play.
    r.play().unwrap();
    let alpha = r.alpha_record().expect("Alpha provisioned");
    assert!(alpha.verified);
    assert_eq!(alpha.manifest_sha256, s.alpha_pin);
    assert_eq!(r.standard(), standard, "Standard untouched by Alpha");
    r.end_game();

    // Never a replacement once anything else is recorded.
    let err = r.stage_private(&s).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidRequest, "{err:?}");
    assert_eq!(r.standard(), standard);
}

#[test]
fn a_build_without_pins_stages_nothing() {
    let r = rig();
    let s = stage_standard(&r);
    assert_eq!(
        super::super::private_stage::run(&r.launcher, r._install.1.path()),
        2
    );
    r.clean();
    assert!(s.dir.join("manifest.json").exists());
}

#[test]
fn unsafe_or_mismatched_private_stages_refuse_before_installing() {
    use crate::alpha::Refusal;
    for case in [
        "standard_manifest",
        "alpha_manifest",
        "not_same_build",
        "swapped",
        "archive",
        "no_archive",
        "existing_standard",
        "unrelated_record",
        "running",
        "operation",
        "wrong_game_build",
    ] {
        let r = rig();
        let mut s = stage_standard(&r);
        let tamper = |p: PathBuf| {
            let mut b = fs::read(&p).unwrap();
            let last = b.len() - 1;
            b[last] ^= 1;
            fs::write(p, b).unwrap();
        };
        let code = match case {
            "standard_manifest" => {
                tamper(s.dir.join("manifest.json"));
                ErrorCode::VerificationFailed
            }
            "alpha_manifest" => {
                tamper(r.sync.staging_dir().join("manifest.json"));
                ErrorCode::VerificationFailed
            }
            "not_same_build" => {
                let p = s.dir.join("manifest.json");
                let mut m: serde_json::Value =
                    serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
                m["display_version"] = "9.9.9".into();
                let bytes = serde_json::to_vec(&m).unwrap();
                fs::write(&p, &bytes).unwrap();
                s.pin = sha_hex(&bytes).parse().unwrap();
                super::refused(Refusal::NotSameBuild(String::new())).code
            }
            "swapped" => {
                fs::copy(
                    r.sync.staging_dir().join("manifest.json"),
                    s.dir.join("manifest.json"),
                )
                .unwrap();
                s.pin = s.alpha_pin;
                ErrorCode::InventoryMismatch
            }
            "archive" => {
                tamper(s.dir.join("archive.7z"));
                ErrorCode::VerificationFailed
            }
            "no_archive" => {
                fs::remove_file(s.dir.join("archive.7z")).unwrap();
                ErrorCode::ProductNotInstalled
            }
            "existing_standard" => {
                fs::create_dir_all(r.root.join("mods/PD2Resurrected")).unwrap();
                fs::write(r.root.join("mods/PD2Resurrected/modinfo.json"), b"{}").unwrap();
                ErrorCode::InventoryMismatch
            }
            "unrelated_record" => {
                let mut other = s.record.clone();
                other.d2r_location = Some(r.root.join("elsewhere"));
                locked(&r.launcher.state)
                    .unwrap()
                    .mark_installed(other)
                    .unwrap();
                ErrorCode::InvalidRequest
            }
            "running" => {
                r.host.processes.lock().unwrap().push(RunningGame {
                    pid: 7,
                    image: r.root.join("D2R.exe"),
                    since: 1,
                });
                ErrorCode::GameRunning
            }
            "operation" => {
                r.launcher.running().ops.insert(
                    ProductId(ALPHA_PRODUCT.into()),
                    (
                        Arc::new(AtomicBool::new(false)),
                        crate::contract::OperationKind::Install,
                    ),
                );
                ErrorCode::OperationInProgress
            }
            _ => {
                fs::write(r.root.join("D2R.exe"), b"not a PE").unwrap();
                ErrorCode::GameBuildUnsupported
            }
        };
        let err = r.stage_private(&s).unwrap_err();
        assert_eq!(err.code, code, "{case}: {err:?}");
        if case == "existing_standard" {
            assert_eq!(
                fs::read(r.root.join("mods/PD2Resurrected/modinfo.json")).unwrap(),
                b"{}",
                "existing content untouched"
            );
        } else {
            assert!(!r.root.join("mods/PD2Resurrected").exists(), "{case}");
        }
        assert!(r.alpha_record().is_none(), "{case}");
        let standard = r.standard_record();
        assert!(
            standard.is_none() || case == "unrelated_record",
            "{case}: {standard:?}"
        );
        assert!(r.host.spawned.lock().unwrap().is_empty(), "{case}");
    }
}

/// A stage interrupted mid-activation leaves its journal and claim; the next
/// stage recovers it and installs, and Alpha then provisions as usual.
#[test]
fn an_interrupted_private_stage_is_recovered_by_the_next_one() {
    use crate::contract::{Boundary, FailAt, FaultPoint};
    let r = rig();
    let s = stage_standard(&r);
    let crash = FailAt {
        boundary: Boundary::StagedMovedToLive,
        point: FaultPoint::BeforeStep,
    };
    assert!(r
        .launcher
        .stage_with(s.pin, s.alpha_pin, &s.dir, &r.sync.staging_dir(), &crash)
        .is_err());
    assert!(r.standard_record().is_none());
    assert!(
        s.dir.join("stage-claim.json").exists(),
        "claim kept while pending"
    );

    r.stage_private(&s).unwrap();
    assert!(r
        .standard_record()
        .is_some_and(|x| x.verified && x.manifest_sha256 == s.pin));
    assert!(!s.dir.join("stage-claim.json").exists(), "claim spent");
    r.play().unwrap();
    assert!(r.alpha_record().is_some_and(|a| a.verified));
    r.end_game();
}

/// Every file under `dir` (recursively) with its bytes.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                todo.push(p);
            } else {
                out.insert(p.clone(), fs::read(&p).unwrap());
            }
        }
    }
    out
}

/// Leaves a public-looking Standard install interrupted in `d2r`: another
/// manifest (other bytes, so another SHA-256) crashed mid-activation.
fn foreign_interrupted_install(r: &Rig, s: &Staged, d2r: &Path) {
    use crate::contract::{Boundary, FailAt, FaultPoint, OperationKind};
    use crate::install::ops::{self, Env};
    use crate::install::plan::Request;
    let mut bytes = fs::read(s.dir.join("manifest.json")).unwrap();
    bytes.push(b'\n');
    let manifest = ReleaseManifest::parse(&bytes).unwrap();
    let downloader = Downloader::local(s.dir.join("archive.7z"));
    let cancel = AtomicBool::new(false);
    let crash = FailAt {
        boundary: Boundary::StagedMovedToLive,
        point: FaultPoint::BeforeStep,
    };
    let env = Env {
        downloader: &downloader,
        seven_zip: &r.launcher.seven_zip,
        state: &r.launcher.state,
        host: &SystemHost,
        injector: &crash,
        cancel: &cancel,
    };
    let req = Request {
        kind: OperationKind::Install,
        d2r,
        release: &manifest,
        release_sha256: sha_hex(&bytes).parse().unwrap(),
        installed: None,
        earlier: &[],
        consent_clean_install: false,
    };
    assert!(ops::run(&env, &req).is_err(), "the simulated crash");
    assert!(crate::install::journal::journal_path(&d2r.join("mods/PD2Resurrected")).exists());
}

/// A cached manifest is not ownership (#340 review): after a failed stage left
/// the pin cached, a different D2R folder with an interrupted public Standard
/// is refused and every byte there, journal included, stays as it was.
#[test]
fn a_foreign_journal_after_a_failed_stage_is_never_recovered() {
    let r = rig();
    let s = stage_standard(&r);
    let archive = fs::read(s.dir.join("archive.7z")).unwrap();
    let mut bad = archive.clone();
    *bad.last_mut().unwrap() ^= 1;
    fs::write(s.dir.join("archive.7z"), &bad).unwrap();
    let err = r.stage_private(&s).unwrap_err();
    assert_eq!(err.code, ErrorCode::VerificationFailed, "{err:?}");
    assert!(
        !s.dir.join("stage-claim.json").exists(),
        "no claim without a journal"
    );
    fs::write(s.dir.join("archive.7z"), &archive).unwrap();

    let other = tempfile::tempdir().unwrap();
    fs::copy(r.root.join("D2R.exe"), other.path().join("D2R.exe")).unwrap();
    foreign_interrupted_install(&r, &s, other.path());
    locked(&r.launcher.state)
        .unwrap()
        .set_preferences(Preferences {
            d2r_location: Some(other.path().to_path_buf()),
            ..Preferences::default()
        })
        .unwrap();
    let before = tree(other.path());

    let err = r.stage_private(&s).unwrap_err();
    assert_eq!(err.code, ErrorCode::RecoveryRequired, "{err:?}");
    assert_eq!(
        tree(other.path()),
        before,
        "foreign files and journal untouched"
    );
    assert!(r.standard_record().is_none());
}

/// A stale claim (a stage that died before its transaction opened) cannot
/// authorize a later unrelated journal in the same folder, nor can a journal
/// that does not parse be recovered.
#[test]
fn a_stale_claim_or_malformed_journal_refuses_and_touches_nothing() {
    for malformed in [false, true] {
        let r = rig();
        let s = stage_standard(&r);
        let claim = serde_json::json!({
            "root": r.root,
            "product": STANDARD_PRODUCT,
            "manifest_sha256": s.pin.to_string(),
            "at": 0,
        });
        fs::write(s.dir.join("stage-claim.json"), claim.to_string()).unwrap();
        foreign_interrupted_install(&r, &s, &r.root);
        if malformed {
            let j = crate::install::journal::journal_path(&r.root.join("mods/PD2Resurrected"));
            fs::write(j, b"{not a journal").unwrap();
        }
        let before = tree(&r.root);
        let err = r.stage_private(&s).unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::RecoveryRequired,
            "{malformed}: {err:?}"
        );
        assert_eq!(tree(&r.root), before, "{malformed}");
        assert!(r.standard_record().is_none());
    }
}

#[test]
fn the_same_departure_survives_old_bytes_and_an_incomplete_pair() {
    let r = rig();
    r.play().unwrap();
    let run = r.host.spawned.lock().unwrap()[0].2[0].1.clone();
    let live = r.world.live();
    let marker = |generation, state: &str| {
        let text = format!(
            r#"{{"version":1,"run":"{run}","pid":{PID},"generation":{generation},"state":"{state}"}}"#
        );
        fs::write(live.join("pd2r-session.json"), text).unwrap();
    };
    let accesses = || r.world.mock.hits("/v1/projects/pd2r/access").len();
    let before = accesses();
    marker(1, "left");
    // An access refresh follows a completed pass over the old, empty profile.
    wait_until("the unchanged departure pass", || accesses() > before);
    let files = session(7);
    r.world.play(&files[..1]);
    std::thread::sleep(Duration::from_millis(2300));
    assert_eq!(r.world.server("a", "softcore").len(), 1);
    r.world.play(&files[1..]);
    wait_until("the delayed pair and stash", || {
        r.world.server("a", "softcore").len() == 2
    });
    assert_eq!(r.host.processes.lock().unwrap()[0].pid, PID);

    marker(2, "in-game");
    r.world.play(&session(8));
    std::thread::sleep(Duration::from_millis(2300));
    assert_eq!(r.world.server("a", "softcore").len(), 2);
    // Restore the accepted bytes before exit. Neither exit nor the next pull
    // may create a second accepted revision for this departure.
    r.world.play(&files);
    r.host.processes.lock().unwrap().clear();
    wait_until("exit", || {
        r.launcher.exit_watches.lock().unwrap().is_empty()
    });
    r.play().unwrap();
    for (name, bytes) in files {
        assert_eq!(fs::read(live.join(name)).unwrap(), bytes);
    }
    assert_eq!(r.world.server("a", "softcore").len(), 2);
    r.host.processes.lock().unwrap().clear();
    wait_until("second exit", || {
        r.launcher.exit_watches.lock().unwrap().is_empty()
    });
}

/// #353: global plugins and patches, set aside for each Alpha game.
const GLOBAL_EXTENSIONS: [(&str, &[u8]); 2] = [
    ("d2rloader/plugins/overlay.dll", b"player plugin"),
    ("d2rloader/patches/tweak.json", b"{\"player\": 1}"),
];

impl Rig {
    /// Adds the player's global extensions; returns the `d2rloader` folder.
    fn add_global_extensions(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        for (rel, bytes) in GLOBAL_EXTENSIONS {
            fs::create_dir_all(self.root.join(rel).parent().unwrap()).unwrap();
            fs::write(self.root.join(rel), bytes).unwrap();
        }
        self.loader()
    }
    fn loader(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        snapshot(&self.root.join("d2rloader"))
    }
    fn held(&self) -> bool {
        crate::alpha::held::pending(&self.root)
    }
    fn play_standard(&self) -> Result<RunningGame, LauncherError> {
        self.launcher.play(
            self.app.handle(),
            &ProductId(STANDARD_PRODUCT.into()),
            Some(&self.account),
        )
    }
}

const GRANT: &str = "RESURRECTED_ACCOUNT_GRANT";
const PIPE: &str = "PD2R_PRESENTATION_PIPE";
const CHAT: &str = "PD2R_CHAT_PIPE";

/// `env` without the companion's pipe, and that pipe's name.
fn split_pipe(mut env: Vec<(String, String)>) -> (Vec<(String, String)>, Option<String>) {
    let at = env.iter().position(|(k, _)| k == PIPE);
    let pipe = at.map(|i| env.remove(i).1);
    (env, pipe)
}

fn env_of(env: &[(&str, &str)]) -> Vec<(String, String)> {
    env.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Both launch paths hand the game the current account's signed grant (#432), and
/// nothing else about the account. Standard starts with the last one offline.
#[test]
fn a_signed_grant_reaches_both_launch_paths_and_offline_standard() {
    use crate::account::tests::Answer;
    for league in [false, true] {
        let r = rig();
        let body = grant(&device(0));
        r.world
            .force("POST /v1/account/grant", Answer::new(200, body.to_string()));
        if league {
            r.play().unwrap();
        } else {
            r.play_standard().unwrap();
            assert!(r.world.mock.hits("/v1/projects/pd2r/access").is_empty());
        }
        let hit = &r.world.mock.hits("/v1/account/grant")[0];
        assert_eq!(hit.auth.as_deref(), Some("Bearer at-a"));
        let (mut env, pipe) = split_pipe(r.host.spawned.lock().unwrap()[0].2.clone());
        assert!(pipe.is_some(), "a signed-in launch gets its companion");
        // Whispers are League only (#405).
        let chat = env.iter().position(|(k, _)| k == CHAT);
        assert_eq!(chat.is_some(), league);
        if league {
            assert!(env.remove(chat.unwrap()).1.starts_with("pd2r-chat-"));
            assert_eq!(env.remove(0).0, "PD2R_ALPHA_RUN");
        }
        let (name, value) = env.remove(0);
        assert_eq!(name, GRANT);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&value).unwrap(),
            body
        );
        assert!(env.is_empty(), "nothing else: {env:?}");
        r.end_game();
        r.world
            .force("POST /v1/account/grant", Answer::new(503, "{}"));
        r.play_standard().unwrap();
        let (env, _) = split_pipe(r.host.spawned.lock().unwrap()[1].2.clone());
        assert_eq!(env, env_of(&[(GRANT, &value)]));
        r.end_game();
    }
}

/// Each signed-in game gets its own companion (#400), answering as the account
/// that started it and only while that game runs; a failed start stops it.
#[cfg(windows)]
#[test]
fn the_companion_lives_with_its_game_and_its_account() {
    use crate::account::companion::tests::over_pipe;
    use crate::account::tests::Answer;
    const ASK: &[u8] = br#"{"op":"grant","version":1}"#;
    for league in [false, true] {
        let r = rig();
        if league {
            r.play().unwrap();
        } else {
            r.play_standard().unwrap();
        }
        let (_, pipe) = split_pipe(r.host.spawned.lock().unwrap()[0].2.clone());
        let pipe = pipe.unwrap();
        let body = grant(&device(0));
        r.world
            .force("POST /v1/account/grant", Answer::new(200, body.to_string()));
        let got = over_pipe(&pipe, ASK).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&got).unwrap(),
            body
        );
        if !league {
            // Another account signs in mid-game: this game owns nothing now.
            r.account.sign_out().unwrap();
            r.account.sign_in().unwrap();
            assert_eq!(over_pipe(&pipe, ASK).unwrap(), b"null");
        }
        r.end_game();
        assert!(over_pipe(&pipe, ASK).is_err(), "stopped with its game");
    }
    let r = rig();
    r.host.fail_spawn.store(true, Ordering::SeqCst);
    r.play_standard().unwrap_err();
    let (_, pipe) = split_pipe(r.host.refused.lock().unwrap()[0].clone());
    assert!(
        over_pipe(&pipe.unwrap(), ASK).is_err(),
        "stopped with its failed start"
    );
    // Signed out: no companion at all.
    r.host.fail_spawn.store(false, Ordering::SeqCst);
    r.account.sign_out().unwrap();
    r.play_standard().unwrap();
    assert_eq!(
        split_pipe(r.host.spawned.lock().unwrap()[0].2.clone()).1,
        None
    );
    r.end_game();
}

#[test]
fn standard_starts_without_a_grant() {
    use crate::account::tests::Answer;
    let r = rig();
    for (status, body) in [(200, "{}"), (404, "{}"), (429, "{}"), (503, "{}")] {
        r.world
            .force("POST /v1/account/grant", Answer::new(status, body));
        r.play_standard().unwrap();
        let (env, pipe) = split_pipe(r.host.spawned.lock().unwrap().last().unwrap().2.clone());
        assert_eq!(env, env_of(&[(GRANT, "null")]));
        assert!(pipe.is_some());
        r.end_game();
    }
    // Signed out: none either, though the last one stays stored.
    r.play_standard().unwrap();
    r.end_game();
    r.account.sign_out().unwrap();
    r.play_standard().unwrap();
    assert_eq!(
        r.host.spawned.lock().unwrap().last().unwrap().2,
        env_of(&[(GRANT, "null")])
    );
    assert_eq!(r.world.mock.hits("/v1/account/grant").len(), 5);
    assert!(r.world.grants().exists());
    r.end_game();
}

/// A build with account sign-in and no season (#437): Standard gets a fresh grant, the
/// stored one with the service down and none signed out; another product never gets any,
/// and League neither runs nor asks for anything.
#[test]
fn an_account_build_without_a_season_grants_standard_only_and_never_asks_for_league() {
    use crate::account::tests::Answer;
    let mut r = rig();
    r.sync = Arc::new(AlphaSync::new(
        r.root.join("no-league"),
        r.root.join("no-league-saves"),
        None,
        Box::new(|| {}),
        Box::new(|_| {}),
    ));
    r.launcher
        .run_alpha_sync(Arc::clone(&r.account), Arc::clone(&r.sync));
    assert_eq!(r.sync.status(Some("a")), LeagueStatus::Unavailable);
    assert_eq!(r.play().unwrap_err().code, ErrorCode::AccountUnavailable);
    let start = |product: &str| {
        let product = ProductId(product.into());
        r.launcher
            .play(r.app.handle(), &product, Some(&r.account))
            .unwrap();
        let env = r.host.spawned.lock().unwrap().last().unwrap().2.clone();
        r.end_game();
        split_pipe(env)
    };

    r.world.force(
        "POST /v1/account/grant",
        Answer::new(200, grant(&device(0)).to_string()),
    );
    let (fresh, pipe) = start(STANDARD_PRODUCT);
    assert_eq!(fresh.len(), 1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&fresh[0].1).unwrap(),
        grant(&device(0))
    );
    assert!(pipe.is_some(), "with its companion");
    r.world
        .force("POST /v1/account/grant", Answer::new(503, "{}"));
    assert_eq!(start(STANDARD_PRODUCT).0, fresh, "the stored one");
    let asked = r.world.mock.hits("/v1/account/grant").len();

    {
        let mut state = locked(&r.launcher.state).unwrap();
        let mut record = state
            .installed_release(&ProductId(STANDARD_PRODUCT.into()))
            .cloned()
            .unwrap();
        record.product_id = ProductId(EOD.into());
        state.mark_installed(record).unwrap();
    }
    assert_eq!(start(EOD), (Vec::new(), None), "nothing for other products");

    r.account.sign_out().unwrap();
    assert_eq!(
        start(STANDARD_PRODUCT),
        (env_of(&[(GRANT, "null")]), None),
        "signed out"
    );
    assert_eq!(r.world.mock.hits("/v1/account/grant").len(), asked);
    for league in ["access", "standings", "challenges"] {
        let path = format!("/v1/projects/pd2r/{league}");
        assert!(r.world.mock.hits(&path).is_empty(), "{path}");
    }
}

#[test]
fn a_grant_after_sign_out_or_switch_never_reaches_standard() {
    use crate::account::tests::Answer;
    for switch in [false, true] {
        let r = rig();
        r.world.force(
            "POST /v1/account/grant",
            Answer::new(200, grant(&device(0)).to_string()),
        );
        let (entered, release) = r.world.hold("/v1/account/grant");
        let launcher = r.launcher.clone();
        let account = r.account.clone();
        let app = r.app.handle().clone();
        let play = std::thread::spawn(move || {
            launcher.play(&app, &ProductId(STANDARD_PRODUCT.into()), Some(&account))
        });
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        r.account.sign_out().unwrap();
        if switch {
            r.account.sign_in().unwrap();
        }
        release.send(()).unwrap();
        play.join().unwrap().unwrap();
        // Never the earlier account's reply: signed out, or another account now.
        assert_eq!(
            r.host.spawned.lock().unwrap()[0].2,
            env_of(&[(GRANT, "null")])
        );
        r.end_game();
    }
}

#[test]
fn alpha_play_sets_global_extensions_aside_for_the_game_and_puts_them_back() {
    let r = rig();
    let standard = r.standard();
    let before = r.add_global_extensions();
    r.play().unwrap();
    assert!(r.held());
    // The loader finds no global extension while Alpha runs.
    for (rel, bytes) in GLOBAL_EXTENSIONS {
        assert!(!r.root.join(rel).exists(), "{rel}");
        let held = rel.replace("d2rloader/", "d2rloader/pd2r-league-held/");
        assert_eq!(fs::read(r.root.join(held)).unwrap(), bytes);
    }
    assert_eq!(r.host.spawned.lock().unwrap().len(), 1);
    r.end_game();
    assert!(!r.held());
    assert_eq!(r.loader(), before, "put back byte for byte");
    assert_eq!(r.standard(), standard, "Standard untouched");
}

#[test]
fn a_failed_launch_after_holding_puts_global_extensions_back() {
    let r = rig();
    let before = r.add_global_extensions();
    r.host.fail_spawn.store(true, Ordering::SeqCst);
    assert!(r.play().is_err());
    assert!(!r.held());
    assert_eq!(r.loader(), before);
    assert!(r.host.spawned.lock().unwrap().is_empty());
}

#[test]
fn a_running_game_refuses_alpha_before_setting_anything_aside() {
    let r = rig();
    let before = r.add_global_extensions();
    r.host.processes.lock().unwrap().push(RunningGame {
        pid: 7,
        image: r.root.join("D2R.exe"),
        since: 1,
    });
    assert_eq!(r.play().unwrap_err().code, ErrorCode::GameRunning);
    assert_eq!(r.loader(), before);
}

/// A crash or quit with extensions set aside: the next start, background retry,
/// Standard Play or Alpha Play puts them back first.
#[test]
fn extensions_left_aside_are_put_back_on_every_path() {
    for path in ["startup", "background", "standard", "alpha"] {
        let r = rig();
        let standard = r.standard();
        let before = r.add_global_extensions();
        crate::alpha::held::hold(&r.root).unwrap();
        assert!(r.held(), "{path}");
        match path {
            "startup" => r.launcher.restore_held_at_start(&r.root),
            "background" => {
                r.launcher
                    .run_alpha_sync(Arc::clone(&r.account), Arc::clone(&r.sync));
                wait_until("the background restore", || !r.held());
            }
            "standard" => {
                r.play_standard().unwrap();
                let (env, _) = split_pipe(r.host.spawned.lock().unwrap()[0].2.clone());
                assert_eq!(env, env_of(&[(GRANT, &no_looks(&device(0)))]));
            }
            _ => {
                r.play().unwrap();
                assert!(r.held(), "held again for this game");
                r.end_game();
            }
        }
        assert!(!r.held(), "{path}");
        assert_eq!(r.loader(), before, "{path}");
        assert_eq!(r.standard().1, standard.1, "{path}");
    }
}

#[test]
fn a_collision_refuses_standard_and_alpha_play_and_keeps_both_files() {
    let r = rig();
    r.add_global_extensions();
    crate::alpha::held::hold(&r.root).unwrap();
    fs::write(r.root.join(GLOBAL_EXTENSIONS[0].0), b"reinstalled").unwrap();
    let after = r.loader();
    assert_eq!(
        r.play_standard().unwrap_err().code,
        ErrorCode::RecoveryRequired
    );
    assert_eq!(r.play().unwrap_err().code, ErrorCode::RecoveryRequired);
    r.launcher.restore_held_at_start(&r.root);
    assert_eq!(r.loader(), after, "both files kept");
    assert!(r.held());
    assert!(r.host.spawned.lock().unwrap().is_empty());
}

#[cfg(windows)]
#[test]
fn a_locked_global_plugin_refuses_alpha_and_moves_nothing() {
    use std::os::windows::fs::OpenOptionsExt;
    let r = rig();
    let before = r.add_global_extensions();
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(r.root.join(GLOBAL_EXTENSIONS[0].0))
        .unwrap();
    assert_eq!(r.play().unwrap_err().code, ErrorCode::RecoveryRequired);
    drop(lock);
    assert!(!r.held());
    assert_eq!(r.loader(), before);
    assert!(r.host.spawned.lock().unwrap().is_empty());
}

/// A challenges body with `objectives` objectives and `rewards` milestones.
fn challenges(season: &str, build: &str, objectives: usize, rewards: usize) -> String {
    crate::alpha::sync::tests::track_json(season, build, objectives, rewards).to_string()
}

#[test]
fn alpha_challenges_are_only_this_seasons_and_installed_builds() {
    use crate::account::tests::Answer;
    let r = rig();
    let build = r.alpha_record().unwrap().release_id;
    let ok = challenges("s1", &build, 12, 4);
    r.world.force(
        "GET /v1/projects/pd2r/challenges",
        Answer::new(200, ok.clone()),
    );
    let report = r.launcher.alpha_challenges(&r.account, &r.sync).unwrap();
    assert_eq!(
        (report.season.as_str(), report.build.as_str()),
        ("s1", build.as_str())
    );
    assert_eq!(report.objectives.len(), 12);
    assert_eq!(report.rewards.len(), 4);
    assert_eq!(report.catalog.revision, 2);
    // Sizes come from the season's catalog, not from code.
    r.world.force(
        "GET /v1/projects/pd2r/challenges",
        Answer::new(200, challenges("s1", &build, 3, 1)),
    );
    let small = r.launcher.alpha_challenges(&r.account, &r.sync).unwrap();
    assert_eq!((small.objectives.len(), small.rewards.len()), (3, 1));
    assert_eq!(
        r.world.mock.hits("/v1/projects/pd2r/challenges")[0]
            .auth
            .as_deref(),
        Some("Bearer at-a")
    );

    // Through the registered handler and the capability ACL.
    r.world.force(
        "GET /v1/projects/pd2r/challenges",
        Answer::new(200, ok.clone()),
    );
    let v = invoke(&r.launcher, &r.account, &r.sync, "get_alpha_challenges").unwrap();
    assert_eq!(v["rewards"].as_array().unwrap().len(), 4);

    for (status, body, code) in [
        (503, ok.clone(), ErrorCode::AccountUnavailable),
        (403, ok, ErrorCode::AccountUnavailable),
        (200, "{\"season\":".into(), ErrorCode::AccountUnavailable),
        (
            200,
            challenges("s1", &build, 12, 4).replace("\"done\":true", "\"done\":false"),
            ErrorCode::AccountUnavailable,
        ),
        (
            200,
            challenges("s1", &build, 12, 4).replace("reward-2", "reward-1"),
            ErrorCode::AccountUnavailable,
        ),
        (
            200,
            challenges("s2", &build, 12, 4),
            ErrorCode::GameBuildUnsupported,
        ),
        (
            200,
            challenges("s1", "pd2r-alpha-other", 12, 4),
            ErrorCode::GameBuildUnsupported,
        ),
    ] {
        r.world.force(
            "GET /v1/projects/pd2r/challenges",
            Answer::new(status, body.clone()),
        );
        let e = r
            .launcher
            .alpha_challenges(&r.account, &r.sync)
            .unwrap_err();
        assert_eq!(e.code, code, "{status} {body}");
    }

    r.account.sign_out().unwrap();
    let hits = r.world.mock.hits("/v1/projects/pd2r/challenges").len();
    let e = r
        .launcher
        .alpha_challenges(&r.account, &r.sync)
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotSignedIn);
    assert_eq!(
        r.world.mock.hits("/v1/projects/pd2r/challenges").len(),
        hits,
        "nothing sent"
    );
}

/// An account that signs out or switches while the request is in flight gets
/// nothing: the answer was for the previous account.
#[test]
fn an_account_change_during_the_challenges_request_returns_nothing() {
    use crate::account::tests::Answer;
    for switch in [false, true] {
        let r = rig();
        let build = r.alpha_record().unwrap().release_id;
        r.world.force(
            "GET /v1/projects/pd2r/challenges",
            Answer::new(200, challenges("s1", &build, 12, 4)),
        );
        let (entered, release) = r.world.hold("/v1/projects/pd2r/challenges");
        let fetch = {
            let (launcher, account, sync) = (r.launcher.clone(), r.account.clone(), r.sync.clone());
            std::thread::spawn(move || launcher.alpha_challenges(&account, &sync))
        };
        entered.recv_timeout(Duration::from_secs(30)).unwrap();
        r.account.sign_out().unwrap();
        if switch {
            r.account.sign_in().unwrap();
        }
        release.send(()).unwrap();
        let e = fetch.join().unwrap().unwrap_err();
        assert_eq!(e.code, ErrorCode::NotSignedIn, "switch: {switch}");
    }
}

// ---- #354: release builds provision Alpha from the verified Standard ----

/// The rig's Standard files as a schema-4 release `version` in packs `config`
/// (`d2rloader/config/`) and `core`, written to `dir`: its manifest bytes and
/// each pack's file.
fn standard_release(
    dir: &Path,
    version: &str,
    payload: &BTreeMap<String, Vec<u8>>,
) -> (Vec<u8>, Vec<PathBuf>) {
    use crate::alpha::STANDARD_FOLDER;
    let base = crate::alpha::tests::staged_manifest_of(STANDARD_FOLDER, 1, &"1".repeat(64));
    let mut doc: serde_json::Value = serde_json::from_slice(&base).unwrap();
    let ownership = |p: &str| {
        (doc["files"].as_array().unwrap().iter())
            .find(|f| f["path"] == p)
            .map_or("managed".to_owned(), |f| {
                f["ownership"].as_str().unwrap().to_owned()
            })
    };
    let group = |p: &str| usize::from(!p.starts_with("d2rloader/config/"));
    let files: Vec<_> = (payload.iter())
        .map(|(p, b)| {
            serde_json::json!({ "path": p, "size": b.len(), "sha256": sha_hex(b),
                "ownership": ownership(p), "pack": group(p) })
        })
        .collect();
    let exe = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/7zip/7za.exe");
    let mut packs = Vec::new();
    let mut packs_json = Vec::new();
    for (i, name) in ["config", "core"].into_iter().enumerate() {
        let members: Vec<_> = payload.iter().filter(|(p, _)| group(p) == i).collect();
        let tree = dir.join(format!("{version}-{name}"));
        for (p, b) in &members {
            let to = tree.join(STANDARD_FOLDER).join(p);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::write(to, b).unwrap();
        }
        let file = dir.join(format!("{version}-{name}.7z"));
        let ok = std::process::Command::new(&exe)
            .current_dir(&tree)
            .args(["a", "-t7z", "-bso0", "-bsp0"])
            .arg(&file)
            .arg(STANDARD_FOLDER)
            .status()
            .unwrap()
            .success();
        assert!(ok, "7-Zip packed the fixture");
        let mut lines: Vec<_> = (members.iter())
            .map(|(p, b)| format!("{p}\t{}\t{}\n", b.len(), sha_hex(b)))
            .collect();
        lines.sort();
        let cid = sha_hex(format!("d2r-pack-content-v1\n{}", lines.concat()).as_bytes());
        let bytes = fs::read(&file).unwrap();
        packs_json.push(serde_json::json!({
            "name": name,
            "content_id": cid,
            "archive": {
                "url": format!("https://fixture.invalid/pd2r/{version}/pack-{cid}.7z"),
                "format": "7z",
                "size": bytes.len(),
                "sha256": sha_hex(&bytes),
                "file_count": members.len(),
                "total_size": members.iter().map(|(_, b)| b.len()).sum::<usize>(),
            }
        }));
        packs.push(file);
    }
    doc["schema_version"] = serde_json::json!(4);
    doc["release_id"] = serde_json::json!(format!("pd2r-{version}"));
    doc["display_version"] = serde_json::json!(version);
    doc.as_object_mut().unwrap().remove("archive");
    doc["packs"] = serde_json::json!(packs_json);
    doc["files"] = serde_json::json!(files);
    let bytes = serde_json::to_vec_pretty(&doc).unwrap();
    ReleaseManifest::parse(&bytes).unwrap();
    (bytes, packs)
}

/// A release build's rig: no Alpha, and the rig's Standard files reinstalled as
/// the schema-4 Standard `0.8.1` through the ordinary transaction (packed when
/// `packed`), its manifest cached as the catalog would. Then a player plugin.
struct Regular {
    r: Rig,
    dir: tempfile::TempDir,
    payload: BTreeMap<String, Vec<u8>>,
}

impl Regular {
    fn new(packed: bool) -> Self {
        Self::with(packed, Downloader::new())
    }

    fn with(packed: bool, downloader: Downloader) -> Self {
        let r = rig_with(downloader);
        let mods = r.root.join("mods");
        fs::remove_file(mods.join("PD2Resurrected/d2rloader/plugins/player.dll")).unwrap();
        let std_root = mods.join("PD2Resurrected");
        let mut payload: BTreeMap<String, Vec<u8>> = (tree(&std_root).into_iter())
            .map(|(p, b)| {
                let rel = p.strip_prefix(&std_root).unwrap();
                (rel.to_string_lossy().replace('\\', "/"), b)
            })
            .collect();
        if packed {
            payload.insert("d2rloader/packed-mpq-v1.txt".into(), b"supported".to_vec());
        }
        fs::remove_dir_all(mods.join("PD2Resurrected")).unwrap();
        fs::remove_dir_all(mods.join(ALPHA_FOLDER_NAME)).unwrap();
        {
            let mut state = locked(&r.launcher.state).unwrap();
            state
                .remove_installed(&ProductId(ALPHA_PRODUCT.into()))
                .unwrap();
            state
                .remove_installed(&ProductId(STANDARD_PRODUCT.into()))
                .unwrap();
        }
        let g = Self {
            r,
            dir: tempfile::tempdir().unwrap(),
            payload,
        };
        g.standard("0.8.1", None);
        fs::write(
            mods.join("PD2Resurrected/d2rloader/plugins/player.dll"),
            b"optional",
        )
        .unwrap();
        g
    }

    /// Installs (or, from `from`, updates to) Standard `version` of the payload,
    /// from its packs placed in the pack cache: nothing is downloaded. Returns
    /// its manifest bytes.
    fn standard(&self, version: &str, from: Option<&ReleaseManifest>) -> Vec<u8> {
        use crate::contract::{NoFaults, OperationKind};
        use crate::install::ops::{self, Env};
        use crate::install::paths::{cached_pack, pack_cache};
        use crate::install::plan::Request;
        let (bytes, files) = standard_release(self.dir.path(), version, &self.payload);
        let manifest = ReleaseManifest::parse(&bytes).unwrap();
        let cache = pack_cache(&self.r.root.join("mods/PD2Resurrected"));
        fs::create_dir_all(&cache).unwrap();
        for (p, f) in manifest.packs.iter().zip(&files) {
            fs::copy(f, cached_pack(&cache, &p.archive)).unwrap();
        }
        let sha: Sha256Digest = sha_hex(&bytes).parse().unwrap();
        let cancel = AtomicBool::new(false);
        let local = Downloader::local(self.dir.path().join("nothing"));
        let env = Env {
            downloader: &local,
            seven_zip: &self.r.launcher.seven_zip,
            state: &self.r.launcher.state,
            host: &SystemHost,
            injector: &NoFaults,
            cancel: &cancel,
        };
        let report = ops::run(
            &env,
            &Request {
                kind: if from.is_some() {
                    OperationKind::Update
                } else {
                    OperationKind::Install
                },
                d2r: &self.r.root,
                release: &manifest,
                release_sha256: sha,
                installed: from,
                earlier: &[],
                consent_clean_install: false,
            },
        )
        .unwrap();
        assert_eq!(report.downloaded_bytes, 0);
        locked(&self.r.launcher.state)
            .unwrap()
            .put_cached(
                &crate::catalog::manifest_identity(&manifest.product_id, &manifest.release_id),
                &bytes,
            )
            .unwrap();
        bytes
    }

    /// The Alpha release derived from the installed Standard, which the league
    /// then confirms.
    fn derived(&self) -> (ReleaseManifest, Sha256Digest) {
        let (m, _, pin, _) = self.r.launcher.derived_alpha().unwrap();
        self.r.world.league.lock().unwrap().build = Some(m.release_id.clone());
        (m, pin)
    }

    fn log(&self) -> String {
        fs::read_to_string(self.r._install.1.path().join("launcher.log")).unwrap_or_default()
    }

    /// Play provisions the derived Alpha with `downloaded` bytes fetched and
    /// launches, Standard untouched; returns the record.
    fn provisions(&self, downloaded: u64) -> InstalledRelease {
        let (m, pin) = self.derived();
        let standard = self.r.standard();
        self.r.play().unwrap();
        let record = self.r.alpha_record().expect("Alpha provisioned");
        assert!(record.verified);
        assert_eq!(
            (&record.release_id, record.manifest_sha256),
            (&m.release_id, pin)
        );
        assert_eq!(self.r.standard(), standard, "Standard untouched");
        let log = self.log();
        let line = log.lines().rfind(|l| l.contains("alpha install:")).unwrap();
        assert!(
            line.contains(&format!("release={} ", m.release_id))
                && line.ends_with(&format!("source=standard downloaded_bytes={downloaded}")),
            "{line}"
        );
        let alpha = self.r.root.join("mods").join(ALPHA_FOLDER_NAME);
        assert!(!alpha.join("d2rloader/plugins/player.dll").exists());
        self.r.end_game();
        record
    }
}

#[test]
fn a_release_build_provisions_alpha_from_a_loose_standard_without_a_download() {
    let g = Regular::new(false);
    let record = g.provisions(0);
    assert!(record.packed_archive.is_none());
    // Repeated Play reinstalls nothing.
    g.r.play().unwrap();
    assert_eq!(g.r.alpha_record(), Some(record));
    assert_eq!(g.log().matches("alpha install:").count(), 1);
    g.r.end_game();
}

#[cfg(feature = "packed-mpq")]
#[test]
fn a_release_build_provisions_alpha_from_a_packed_standard_without_a_download() {
    let g = Regular::new(true);
    assert!(g
        .r
        .root
        .join("mods/PD2Resurrected/PD2Resurrected.mpq")
        .is_file());
    let record = g.provisions(0);
    assert!(record.packed_archive.is_some());
    assert!(g.r.root.join("mods/PD2RLeague/PD2RLeague.mpq").is_file());
}

#[test]
fn an_edited_standard_file_fetches_only_its_pack() {
    let dir = tempfile::tempdir().unwrap();
    let config_pack = dir.path().join("config.7z");
    let g = Regular::with(false, Downloader::local(config_pack.clone()));
    let config = "d2rloader/config/d2rloader.toml";
    let path = g.r.root.join("mods/PD2Resurrected").join(config);
    fs::write(&path, b"# player edit\n").unwrap();
    let (m, _) = g.derived();
    // Only `config` can be fetched: the local source is that pack alone.
    let config_file = g.dir.path().join("0.8.1-config.7z");
    fs::copy(&config_file, &config_pack).unwrap();
    g.provisions(m.packs[0].archive.size);
    assert_eq!(
        fs::read(g.r.root.join("mods/PD2RLeague").join(config)).unwrap(),
        g.payload[config]
    );
    assert_eq!(fs::read(&path).unwrap(), b"# player edit\n");
}

#[test]
fn alpha_follows_a_standard_update_through_the_seeded_update() {
    follows_a_standard_update(false);
}

#[cfg(feature = "packed-mpq")]
#[test]
fn a_packed_alpha_follows_a_standard_update_through_the_seeded_update() {
    follows_a_standard_update(true);
}

fn follows_a_standard_update(packed: bool) {
    let mut g = Regular::new(packed);
    let first = g.provisions(0);
    let old = ReleaseManifest::parse(&g.standard_bytes()).unwrap();
    g.payload
        .insert("d2rloader/patches/fix.json".into(), b"{\"v\":2}".to_vec());
    g.standard("0.8.2", Some(&old));
    g.derived();
    // Standard has moved ahead independently. Automatic provisioning
    // must not replace Alpha while a previous game is still unconfirmed.
    g.r.world.play(&session(3));
    assert_eq!(g.r.play().unwrap_err().code, ErrorCode::AccountUnavailable);
    assert_eq!(g.r.alpha_record().as_ref(), Some(&first));
    g.r.world.league.lock().unwrap().compatible_upload_builds = vec![first.release_id.clone()];
    let record = g.provisions(0);
    assert_eq!(record.release_id, "pd2r-alpha-0.8.2");
    assert_eq!(record.packed_archive.is_some(), packed);
    assert!(g
        .log()
        .contains("release=pd2r-alpha-0.8.2 kind=Update source=standard"));
    assert_ne!(record.manifest_sha256, first.manifest_sha256);
    assert_eq!(
        fs::read(g.r.root.join("mods/PD2RLeague/d2rloader/patches/fix.json")).unwrap(),
        b"{\"v\":2}"
    );
}

#[test]
fn a_release_build_refuses_another_build_or_season_before_any_write() {
    let g = Regular::new(false);
    let standard = g.r.standard();
    g.derived();
    g.r.world.league.lock().unwrap().build = Some("pd2r-alpha-0.0.1".into());
    let err = g.r.play().unwrap_err();
    assert_eq!(err.code, ErrorCode::GameBuildUnsupported, "{err:?}");
    g.r.untouched(&standard);

    g.derived();
    let other = Arc::new(g.r.world.sync_for("s2"));
    let err =
        g.r.launcher
            .play_alpha(g.r.app.handle(), &g.r.account, &other)
            .unwrap_err();
    assert_eq!(err.code, ErrorCode::GameBuildUnsupported, "{err:?}");
    g.r.untouched(&standard);
}

impl Regular {
    /// The installed Standard's cached manifest bytes.
    fn standard_bytes(&self) -> Vec<u8> {
        let mut state = locked(&self.r.launcher.state).unwrap();
        let r = state
            .installed_release(&ProductId(STANDARD_PRODUCT.into()))
            .cloned()
            .unwrap();
        state
            .cached(&crate::catalog::manifest_identity(
                &r.product_id,
                &r.release_id,
            ))
            .unwrap()
            .bytes
    }
}

#[test]
fn first_alpha_setup_emits_meaningful_phases_and_outcome_even_when_launch_fails() {
    use crate::contract::{OperationKind, OperationOutcome};
    use tauri::Listener;

    let g = Regular::new(false);
    let phases = Arc::new(Mutex::new(Vec::<Phase>::new()));
    let outcomes = Arc::new(Mutex::new(Vec::<OperationOutcome>::new()));
    let p_cap = Arc::clone(&phases);
    let o_cap = Arc::clone(&outcomes);
    g.r.app.listen(super::PROGRESS_EVENT, move |event| {
        if let Ok(v) = serde_json::from_str::<Versioned<ProgressEvent>>(event.payload()) {
            if v.data.product_id.0 == ALPHA_PRODUCT {
                p_cap.lock().unwrap().push(v.data.phase);
            }
        }
    });
    g.r.app
        .listen(crate::app::operations::OUTCOME_EVENT, move |event| {
            if let Ok(v) = serde_json::from_str::<Versioned<OperationOutcome>>(event.payload()) {
                if match &v.data {
                    OperationOutcome::Succeeded { product_id, .. }
                    | OperationOutcome::Cancelled { product_id, .. }
                    | OperationOutcome::Failed { product_id, .. } => product_id.0 == ALPHA_PRODUCT,
                } {
                    o_cap.lock().unwrap().push(v.data);
                }
            }
        });

    // Force spawn to fail after setup succeeds so we prove setup outcome is emitted
    // separately before launch fails.
    g.r.host.fail_spawn.store(true, Ordering::SeqCst);
    let (m, _) = g.derived();
    g.r.world.league.lock().unwrap().build = Some(m.release_id);
    let err = g.r.play().unwrap_err();
    assert_eq!(err.code, ErrorCode::LaunchFailed, "{err:?}");

    let seen_phases = phases.lock().unwrap().clone();
    assert!(seen_phases.contains(&Phase::Reusing), "{seen_phases:?}");
    assert!(seen_phases.contains(&Phase::Verifying), "{seen_phases:?}");
    assert!(seen_phases.contains(&Phase::Activating), "{seen_phases:?}");
    assert!(seen_phases.contains(&Phase::Launching), "{seen_phases:?}");
    assert_eq!(seen_phases.last(), Some(&Phase::Launching));

    let seen_outcomes = outcomes.lock().unwrap().clone();
    assert!(
        matches!(
            seen_outcomes.as_slice(),
            [OperationOutcome::Succeeded { product_id, kind: OperationKind::Install, .. }]
                if product_id.0 == ALPHA_PRODUCT
        ),
        "{seen_outcomes:?}"
    );
}

#[cfg(feature = "packed-mpq")]
#[test]
fn packed_alpha_setup_emits_packing_and_verifying_phases() {
    use tauri::Listener;

    let g = Regular::new(true);
    let phases = Arc::new(Mutex::new(Vec::<Phase>::new()));
    let p_cap = Arc::clone(&phases);
    g.r.app.listen(super::PROGRESS_EVENT, move |event| {
        if let Ok(v) = serde_json::from_str::<Versioned<ProgressEvent>>(event.payload()) {
            if v.data.product_id.0 == ALPHA_PRODUCT {
                p_cap.lock().unwrap().push(v.data.phase);
            }
        }
    });

    let _record = g.provisions(0);
    let seen = phases.lock().unwrap().clone();
    assert!(seen.contains(&Phase::Reusing), "{seen:?}");
    assert!(seen.contains(&Phase::Packing), "{seen:?}");
    assert!(seen.contains(&Phase::Verifying), "{seen:?}");
    assert!(seen.contains(&Phase::Launching), "{seen:?}");
}

#[test]
fn alpha_setup_failure_emits_failed_outcome_without_succeeded() {
    use crate::contract::OperationOutcome;
    use tauri::Listener;

    let g = Regular::new(false);
    let outcomes = Arc::new(Mutex::new(Vec::<OperationOutcome>::new()));
    let o_cap = Arc::clone(&outcomes);
    g.r.app
        .listen(crate::app::operations::OUTCOME_EVENT, move |event| {
            if let Ok(v) = serde_json::from_str::<Versioned<OperationOutcome>>(event.payload()) {
                if match &v.data {
                    OperationOutcome::Succeeded { product_id, .. }
                    | OperationOutcome::Cancelled { product_id, .. }
                    | OperationOutcome::Failed { product_id, .. } => product_id.0 == ALPHA_PRODUCT,
                } {
                    o_cap.lock().unwrap().push(v.data);
                }
            }
        });

    let (m, _) = g.derived();
    g.r.world.league.lock().unwrap().build = Some("pd2r-alpha-0.0.1".into());
    let err = g.r.play().unwrap_err();
    assert_eq!(err.code, ErrorCode::GameBuildUnsupported, "{err:?}");
    assert_ne!(m.release_id, "pd2r-alpha-0.0.1");

    let seen_outcomes = outcomes.lock().unwrap().clone();
    assert!(
        matches!(
            seen_outcomes.as_slice(),
            [OperationOutcome::Failed { product_id, .. }]
                if product_id.0 == ALPHA_PRODUCT
        ),
        "{seen_outcomes:?}"
    );
}

#[test]
fn loader_settings_refusals_report_alpha_loader_settings_not_inventory_mismatch() {
    for (config, want_reason) in [
        (
            "[d2rloader.developer]\nenable_console = true\n",
            "enable_console",
        ),
        (
            "[d2rloader]\nlaunch_arguments = \"-debug_mode\"\n",
            "launch_arguments_debug",
        ),
        (
            "[d2rloader.advanced]\nallow_mod_extensions = false\n",
            "allow_mod_extensions",
        ),
        (
            "[d2rloader.advanced]\nask_before_mod_extensions = false\n",
            "ask_before_mod_extensions",
        ),
        (
            "[d2rloader.advanced]\ntrusted_mods = [\"*\"]\n",
            "trusted_mods",
        ),
        ("[d2rloader\n", "config_malformed"),
        (
            "[d2rloader.advanced]\ntrusted_mods = []\nTrusted_Mods = []\n",
            "config_duplicate_key",
        ),
        (
            "[d2rloader]\nlaunch_arguments = \"-mod PD2Resurrected\"\n",
            "launch_arguments_mod",
        ),
    ] {
        let r = rig();
        r.set_global(config);
        let err = r.play().unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::AlphaLoaderSettings,
            "config={config:?} err={err:?}"
        );
        assert!(
            err.message.starts_with(&format!("{want_reason}: ")),
            "expected reason {want_reason:?}, got {:?}",
            err.message
        );
        assert!(r.host.spawned.lock().unwrap().is_empty());
    }

    // Missing global config is also a Loader settings refusal, not an install mismatch.
    let r = rig();
    fs::remove_file(r.root.join(GLOBAL_CONFIG)).unwrap();
    let err = r.play().unwrap_err();
    assert_eq!(err.code, ErrorCode::AlphaLoaderSettings, "{err:?}");
    assert!(err.message.starts_with("config_missing: "), "{err:?}");
    assert!(r.host.spawned.lock().unwrap().is_empty());

    // Genuine file mismatch still maps to InventoryMismatch.
    let r = rig();
    fs::write(
        r.root
            .join("mods/PD2RLeague/d2rloader/plugins/unapproved.dll"),
        b"extra",
    )
    .unwrap();
    let err = r.play().unwrap_err();
    assert_eq!(err.code, ErrorCode::InventoryMismatch, "{err:?}");
    assert!(r.host.spawned.lock().unwrap().is_empty());

    // Exhaustive check for ModConfigUnsafe mapping.
    let err = super::refused(Refusal::ModConfigUnsafe("d2rloader.developer".into()));
    assert_eq!(err.code, ErrorCode::AlphaLoaderSettings, "{err:?}");
    assert!(err.message.starts_with("mod_config_unsafe: "), "{err:?}");
}

/// Catalog provider for direct Alpha update tests (#367): reads recommended and
/// installed manifests from State's cache by real SHA-256.
type RecommendedRef = Arc<Mutex<Option<(String, Sha256Digest)>>>;

struct RecommendedStandard(RecommendedRef);

impl Releases for RecommendedStandard {
    fn recommended(&self, state: &mut StateStore, p: &ProductId) -> Result<Release, LauncherError> {
        if p.0 != STANDARD_PRODUCT {
            return Err(LauncherError::new(ErrorCode::UnknownProduct, "unknown"));
        }
        let (release_id, sha) = self
            .0
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| LauncherError::new(ErrorCode::MetadataInvalid, "offline"))?;
        let c = state
            .cached(&crate::catalog::manifest_identity(p, &release_id))
            .filter(|c| c.sha256 == sha)
            .ok_or_else(|| LauncherError::new(ErrorCode::MetadataInvalid, "missing manifest"))?;
        Ok(Release {
            manifest: ReleaseManifest::parse(&c.bytes)?,
            sha256: c.sha256,
        })
    }

    fn installed(
        &self,
        state: &mut StateStore,
        r: &InstalledRelease,
    ) -> Result<Release, LauncherError> {
        let c = state
            .cached(&crate::catalog::manifest_identity(
                &r.product_id,
                &r.release_id,
            ))
            .filter(|c| c.sha256 == r.manifest_sha256)
            .ok_or_else(|| LauncherError::new(ErrorCode::MetadataInvalid, "missing installed"))?;
        Ok(Release {
            manifest: ReleaseManifest::parse(&c.bytes)?,
            sha256: c.sha256,
        })
    }
}

fn direct_update_rig(packed: bool) -> (Regular, RecommendedRef) {
    let rec = Arc::new(Mutex::new(None));
    let g = Regular::new(packed);
    // Replace the release resolver with one that serves the cached recommended Standard.
    let state = StateStore::open(g.r._install.1.path());
    let seven_zip = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/7zip/7za.exe");
    let mut launcher = Launcher::new(
        state,
        Box::new(RecommendedStandard(Arc::clone(&rec))),
        Downloader::new(),
        SevenZip::bundled(&seven_zip).unwrap(),
        Box::new(SystemHost),
        Box::new(g.r.host.clone()),
        Box::new(NoDesktop),
    );
    launcher.recovered.store(true, Ordering::SeqCst);
    launcher.handoff_grace = Duration::from_millis(50);
    launcher.alpha_loader = Box::leak(Box::new(trusted()));
    let mut g = g;
    g.r.launcher = Arc::new(launcher);
    // Provision initial Alpha 0.8.1 matching Standard 0.8.1.
    let _ = g.provisions(0);
    assert!(!g.r.launcher.alpha_update_available());
    (g, rec)
}

impl Regular {
    /// Publishes Standard `version` into State's cache and places its packs in
    /// the pack cache so updates run offline with zero network dependency.
    fn publish_standard(
        &self,
        version: &str,
        rec: &RecommendedRef,
        place_packs: bool,
    ) -> (ReleaseManifest, Sha256Digest, Vec<PathBuf>) {
        use crate::install::paths::{cached_pack, pack_cache};
        let (bytes, files) = standard_release(self.dir.path(), version, &self.payload);
        let manifest = ReleaseManifest::parse(&bytes).unwrap();
        let sha: Sha256Digest = sha_hex(&bytes).parse().unwrap();
        if place_packs {
            let cache = pack_cache(&self.r.root.join("mods/PD2Resurrected"));
            fs::create_dir_all(&cache).unwrap();
            for (p, f) in manifest.packs.iter().zip(&files) {
                fs::copy(f, cached_pack(&cache, &p.archive)).unwrap();
            }
        }
        locked(&self.r.launcher.state)
            .unwrap()
            .put_cached(
                &crate::catalog::manifest_identity(&manifest.product_id, &manifest.release_id),
                &bytes,
            )
            .unwrap();
        *rec.lock().unwrap() = Some((manifest.release_id.clone(), sha));
        (manifest, sha, files)
    }
}

#[test]
fn alpha_direct_update_updates_standard_once_then_alpha_and_preserves_saves() {
    alpha_direct_update_case(false);
}

#[cfg(feature = "packed-mpq")]
#[test]
fn packed_alpha_direct_update_updates_standard_once_then_alpha_with_reuse() {
    alpha_direct_update_case(true);
}

fn alpha_direct_update_case(packed: bool) {
    use crate::contract::{OperationKind, OperationOutcome};
    use tauri::Listener;

    let (mut g, rec) = direct_update_rig(packed);
    let saves_dir = g.r.sync.save_folder().to_path_buf();
    fs::create_dir_all(&saves_dir).unwrap();
    fs::write(saves_dir.join("Hero.d2s"), b"alpha-save-bytes").unwrap();
    let std_plugin =
        g.r.root
            .join("mods/PD2Resurrected/d2rloader/plugins/player.dll");
    assert_eq!(fs::read(&std_plugin).unwrap(), b"optional");

    g.payload
        .insert("d2rloader/patches/fix.json".into(), b"{\"v\":2}".to_vec());
    let (std_new, std_sha, _) = g.publish_standard("0.8.2", &rec, true);
    g.r.world.league.lock().unwrap().build = Some("pd2r-alpha-0.8.2".into());

    let phases = Arc::new(Mutex::new(Vec::<Phase>::new()));
    let outcomes = Arc::new(Mutex::new(Vec::<OperationOutcome>::new()));
    let p_cap = Arc::clone(&phases);
    let o_cap = Arc::clone(&outcomes);
    g.r.app.listen(super::PROGRESS_EVENT, move |event| {
        if let Ok(v) = serde_json::from_str::<Versioned<ProgressEvent>>(event.payload()) {
            if v.data.product_id.0 == ALPHA_PRODUCT {
                p_cap.lock().unwrap().push(v.data.phase);
            }
        }
    });
    g.r.app
        .listen(crate::app::operations::OUTCOME_EVENT, move |event| {
            if let Ok(v) = serde_json::from_str::<Versioned<OperationOutcome>>(event.payload()) {
                if match &v.data {
                    OperationOutcome::Succeeded { product_id, .. }
                    | OperationOutcome::Cancelled { product_id, .. }
                    | OperationOutcome::Failed { product_id, .. } => product_id.0 == ALPHA_PRODUCT,
                } {
                    o_cap.lock().unwrap().push(v.data);
                }
            }
        });

    let res =
        g.r.launcher
            .update_alpha(g.r.app.handle(), &g.r.account, &g.r.sync)
            .unwrap();
    assert!(res.standard_updated);
    assert!(res.alpha_updated);
    assert_eq!(res.release_id, "pd2r-alpha-0.8.2");
    assert_eq!(res.display_version, "0.8.2");

    let std_rec = locked(&g.r.launcher.state)
        .unwrap()
        .installed_release(&ProductId(STANDARD_PRODUCT.into()))
        .cloned()
        .unwrap();
    assert_eq!(std_rec.release_id, std_new.release_id);
    assert_eq!(std_rec.manifest_sha256, std_sha);

    let alpha_rec = g.r.alpha_record().unwrap();
    assert_eq!(alpha_rec.release_id, "pd2r-alpha-0.8.2");
    assert_eq!(alpha_rec.packed_archive.is_some(), packed);
    assert!(!g.r.launcher.alpha_update_available());

    assert_eq!(
        fs::read(g.r.root.join("mods/PD2RLeague/d2rloader/patches/fix.json")).unwrap(),
        b"{\"v\":2}"
    );
    assert_eq!(fs::read(&std_plugin).unwrap(), b"optional");
    assert_eq!(
        fs::read(saves_dir.join("Hero.d2s")).unwrap(),
        b"alpha-save-bytes"
    );

    let seen_phases = phases.lock().unwrap().clone();
    assert!(seen_phases.contains(&Phase::Reusing), "{seen_phases:?}");
    assert!(seen_phases.contains(&Phase::Verifying), "{seen_phases:?}");
    if packed {
        assert!(seen_phases.contains(&Phase::Packing), "{seen_phases:?}");
    }
    let seen_outcomes = outcomes.lock().unwrap().clone();
    assert!(
        matches!(
            seen_outcomes.as_slice(),
            [OperationOutcome::Succeeded { product_id, kind: OperationKind::Update, .. }]
                if product_id.0 == ALPHA_PRODUCT
        ),
        "{seen_outcomes:?}"
    );
}

#[test]
fn alpha_direct_update_skips_standard_when_already_current() {
    let (mut g, rec) = direct_update_rig(false);
    let old_std = ReleaseManifest::parse(&g.standard_bytes()).unwrap();
    g.payload
        .insert("d2rloader/patches/fix.json".into(), b"{\"v\":2}".to_vec());
    // Manually update Standard to 0.8.2 first, leaving Alpha on 0.8.1.
    let std_bytes = g.standard("0.8.2", Some(&old_std));
    let std_sha: Sha256Digest = sha_hex(&std_bytes).parse().unwrap();
    *rec.lock().unwrap() = Some(("pd2r-0.8.2".into(), std_sha));
    g.r.world.league.lock().unwrap().build = Some("pd2r-alpha-0.8.2".into());
    assert!(g.r.launcher.alpha_update_available());

    let res =
        g.r.launcher
            .update_alpha(g.r.app.handle(), &g.r.account, &g.r.sync)
            .unwrap();
    assert!(!res.standard_updated, "Standard was already current");
    assert!(res.alpha_updated);
    assert_eq!(res.release_id, "pd2r-alpha-0.8.2");
    assert!(!g.r.launcher.alpha_update_available());
    assert_eq!(g.r.alpha_record().unwrap().release_id, "pd2r-alpha-0.8.2");
}

#[test]
fn alpha_update_recovers_earlier_save_before_touching_either_install() {
    let (mut g, rec) = direct_update_rig(false);
    let standard = g.r.standard();
    let alpha = g.r.alpha_record().unwrap();
    g.r.world.play(&session(7));
    g.payload
        .insert("d2rloader/patches/fix.json".into(), br#"{"v":2}"#.to_vec());
    g.publish_standard("0.8.2", &rec, true);
    g.r.world.league.lock().unwrap().build = Some("pd2r-alpha-0.8.2".into());
    let update = || {
        g.r.launcher
            .update_alpha(g.r.app.handle(), &g.r.account, &g.r.sync)
    };
    assert_eq!(update().unwrap_err().code, ErrorCode::AccountUnavailable);
    assert_eq!(g.r.standard(), standard);
    assert_eq!(g.r.alpha_record().as_ref(), Some(&alpha));

    g.r.world.league.lock().unwrap().compatible_upload_builds = vec![alpha.release_id];
    assert!(update().unwrap().alpha_updated);
    assert_eq!(g.r.world.server("a", "softcore").len(), 2);
}

#[test]
fn alpha_direct_update_refuses_ineligible_target_before_any_write() {
    let (mut g, rec) = direct_update_rig(false);
    let std_before = g.r.standard();
    let alpha_before = g.r.alpha_record();
    g.payload
        .insert("d2rloader/patches/fix.json".into(), b"{\"v\":2}".to_vec());
    g.publish_standard("0.8.2", &rec, true);
    // Service only accepts 0.8.1, so 0.8.2 is not Alpha-eligible yet.
    g.r.world.league.lock().unwrap().build = Some("pd2r-alpha-0.8.1".into());

    let err =
        g.r.launcher
            .update_alpha(g.r.app.handle(), &g.r.account, &g.r.sync)
            .unwrap_err();
    assert_eq!(err.code, ErrorCode::GameBuildUnsupported, "{err:?}");
    assert_eq!(g.r.standard(), std_before, "Standard untouched");
    assert_eq!(g.r.alpha_record(), alpha_before, "Alpha untouched");
}

#[test]
fn alpha_direct_update_partial_failure_leaves_standard_current_and_retry_skips_it() {
    use crate::install::paths::{cached_pack, pack_cache};
    let (mut g, rec) = direct_update_rig(false);
    g.payload
        .insert("d2rloader/patches/fix.json".into(), b"{\"v\":2}".to_vec());
    let (std_new, std_sha, _) = g.publish_standard("0.8.2", &rec, true);
    g.r.world.league.lock().unwrap().build = Some("pd2r-alpha-0.8.2".into());

    // Place a read-only/conflicting Alpha directory sentinel? Easier: mark Alpha's
    // folder with an unknown file matching a managed path or lock a file, or even
    // simpler: drop Alpha's cached manifest so `provision_alpha_inner` fails after
    // Standard updates cleanly.
    let alpha_old_id =
        crate::catalog::manifest_identity(&ProductId(ALPHA_PRODUCT.into()), "pd2r-alpha-0.8.1");
    let alpha_old_bytes = locked(&g.r.launcher.state)
        .unwrap()
        .cached(&alpha_old_id)
        .unwrap()
        .bytes;
    let alpha_cache_blob = locked(&g.r.launcher.state)
        .unwrap()
        .cached_blob(&alpha_old_id)
        .unwrap()
        .1;
    // Corrupt/remove the cached old Alpha manifest blob to force Stage 2 to fail
    // right after Stage 1 (Standard update) commits.
    fs::remove_file(&alpha_cache_blob).unwrap();

    let err =
        g.r.launcher
            .update_alpha(g.r.app.handle(), &g.r.account, &g.r.sync)
            .unwrap_err();
    assert_eq!(err.code, ErrorCode::MetadataInvalid, "{err:?}");

    // Standard IS updated to 0.8.2; Alpha is still on 0.8.1.
    let std_rec = locked(&g.r.launcher.state)
        .unwrap()
        .installed_release(&ProductId(STANDARD_PRODUCT.into()))
        .cloned()
        .unwrap();
    assert_eq!(std_rec.release_id, std_new.release_id);
    assert_eq!(std_rec.manifest_sha256, std_sha);
    assert_eq!(g.r.alpha_record().unwrap().release_id, "pd2r-alpha-0.8.1");
    assert!(g.r.launcher.alpha_update_available());

    // Restore Alpha's cached manifest and clear Standard's pack cache so retry
    // proves Standard is NOT re-downloaded or re-updated.
    locked(&g.r.launcher.state)
        .unwrap()
        .put_cached(&alpha_old_id, &alpha_old_bytes)
        .unwrap();
    let cache = pack_cache(&g.r.root.join("mods/PD2Resurrected"));
    for p in &std_new.packs {
        let _ = fs::remove_file(cached_pack(&cache, &p.archive));
    }

    let retry =
        g.r.launcher
            .update_alpha(g.r.app.handle(), &g.r.account, &g.r.sync)
            .unwrap();
    assert!(!retry.standard_updated, "retry skipped Standard");
    assert!(retry.alpha_updated, "retry completed Alpha");
    assert_eq!(retry.release_id, "pd2r-alpha-0.8.2");
    assert!(!g.r.launcher.alpha_update_available());
    assert_eq!(g.r.alpha_record().unwrap().release_id, "pd2r-alpha-0.8.2");
}
