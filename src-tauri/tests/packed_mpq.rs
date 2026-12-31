#![cfg(all(windows, feature = "packed-mpq"))]

mod support;

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Mutex},
};

use resurrected_launcher_lib::{
    catalog::ReleaseManifest,
    contract::{Boundary, FailAt, FaultInjector, FaultPoint, NoFaults, OperationKind},
    install::{
        download::Downloader,
        ops::{self, Env},
        plan::Request,
        preflight::{Host, SystemHost},
        transaction::Recovery,
    },
    state::StateStore,
};
use support::*;

const MPQ: &str = "PD2Resurrected.mpq";

struct NoRoomForMpq;

impl Host for NoRoomForMpq {
    fn free_space(&self, path: &Path) -> io::Result<u64> {
        Ok(
            if path.to_string_lossy().ends_with(".resurrected-staging") {
                0
            } else {
                u64::MAX
            },
        )
    }

    fn processes_using(&self, _: &[PathBuf]) -> Vec<String> {
        Vec::new()
    }
}

#[test]
fn fresh_skip_release_recover_atomic_swap_and_fall_back() {
    let server = FixtureServer::start();
    let first = mpq_pack_release(PACK_1);
    let fourth = mpq_pack_release(PACK_4);
    let fifth = mpq_pack_release(PACK_5);
    let first_m = server.serve_packs(&first);
    let fourth_m = server.serve_packs(&fourth);
    let fifth_m = server.serve_packs(&fifth);
    let game = DisposableGame::new();
    let root = game.product_root(&first);
    let state_dir = tempfile::tempdir().unwrap();
    let state = Mutex::new(StateStore::open(state_dir.path()));
    let seven_zip = seven_zip();
    let downloader = Downloader::with_tls(server.tls_config());
    let cancel = AtomicBool::new(false);
    let env = |injector, host| Env {
        downloader: &downloader,
        seven_zip: &seven_zip,
        state: &state,
        host,
        injector,
        cancel: &cancel,
    };
    let normal = env(&NoFaults as &dyn FaultInjector, &SystemHost as &dyn Host);
    let req = |kind, release: &FixtureRelease, manifest, installed| Request {
        kind,
        d2r: game.d2r(),
        release: manifest,
        release_sha256: sha256(&release.manifest_json),
        installed,
        earlier: &[],
        consent_clean_install: false,
    };

    ops::run(
        &normal,
        &req(OperationKind::Install, &first, &first_m, None),
    )
    .unwrap();
    let previous = fs::read(root.join(MPQ)).unwrap();
    assert_eq!(&previous[..4], b"MPQ\x1a");
    assert_eq!(&previous[12..14], &[0, 0]);
    let player = add_unknown_plugin(&root);
    let filter = edit_loot_filter(&root);
    let fresh_hits = server.hits().len();
    let delta = req(OperationKind::Update, &fourth, &fourth_m, Some(&first_m));
    assert_eq!(ops::inspect(&normal, &delta).unwrap().packs.len(), 2);
    ops::run(&normal, &delta).unwrap();
    let fourth_bytes = fs::read(root.join(MPQ)).unwrap();
    assert_ne!(fourth_bytes, previous);
    assert_eq!(server.hits().len() - fresh_hits, 2);
    assert_eq!(fs::read(root.join(UNKNOWN_PLUGIN)).unwrap(), player);
    assert_eq!(fs::read(root.join(LOOT_FILTER)).unwrap(), filter);

    let delta = req(OperationKind::Update, &fifth, &fifth_m, Some(&fourth_m));
    let crash = FailAt {
        boundary: Boundary::StagedMovedToLive,
        point: FaultPoint::AfterEntry(0),
    };
    let stopped = env(&crash, &SystemHost);
    let before_retry = server.hits().len();
    assert!(ops::run(&stopped, &delta).is_err());
    assert_ne!(
        fs::read(root.join(MPQ)).unwrap(),
        fourth_bytes,
        "archive was already swapped"
    );
    assert_eq!(
        ops::recover(&normal, game.d2r(), &fifth_m).unwrap(),
        Recovery::RolledBack
    );
    assert_eq!(fs::read(root.join(MPQ)).unwrap(), fourth_bytes);
    assert_eq!(server.hits().len(), before_retry + 1);
    let no_room = env(&NoFaults, &NoRoomForMpq);
    assert!(ops::run(&no_room, &delta).is_err());
    assert_eq!(fs::read(root.join(MPQ)).unwrap(), fourth_bytes);
    ops::run(&normal, &delta).unwrap();
    assert_eq!(
        server.hits().len(),
        before_retry + 1,
        "the verified pack survived both retries"
    );
    assert_ne!(fs::read(root.join(MPQ)).unwrap(), fourth_bytes);

    let uninstall = req(OperationKind::Uninstall, &fifth, &fifth_m, Some(&fifth_m));
    ops::run(&normal, &uninstall).unwrap();
    assert!(!root.join(MPQ).exists());
    assert_eq!(fs::read(root.join(UNKNOWN_PLUGIN)).unwrap(), player);
    ops::run(
        &no_room,
        &req(OperationKind::Install, &first, &first_m, None),
    )
    .unwrap();
    assert!(
        root.join(MPQ).join("modinfo.json").is_file(),
        "a fresh failure commits verified loose files"
    );
    assert!(state
        .lock()
        .unwrap()
        .installed_release(&first_m.product_id)
        .unwrap()
        .packed_archive
        .is_none());

    // A verified loose install of this exact version requires no network.
    let migrate = req(OperationKind::Update, &first, &first_m, Some(&first_m));
    let live = root.join(MPQ);
    let before = server.hits().len();
    let sidecar = root.join("pd2r-lan-host.txt");
    fs::write(&sidecar, b"local override").unwrap();
    let unknown = live.join("custom.txt");
    fs::write(&unknown, b"keep").unwrap();
    assert!(ops::run(&normal, &migrate).is_err());
    assert_eq!(fs::read(&unknown).unwrap(), b"keep");
    fs::remove_file(unknown).unwrap();
    let info = live.join("modinfo.json");
    let original = fs::read(&info).unwrap();
    fs::write(&info, vec![b'x'; original.len()]).unwrap();
    assert!(ops::run(&normal, &migrate).is_err());
    assert_eq!(fs::read(&info).unwrap(), vec![b'x'; original.len()]);
    fs::write(&info, &original).unwrap();
    assert!(ops::run(&no_room, &migrate).is_err());
    assert!(live.is_dir());
    assert!(ops::inspect(&normal, &migrate).unwrap().packs.is_empty());
    assert!(ops::run(&stopped, &migrate).is_err());
    assert!(live.is_file());
    assert_eq!(
        ops::recover(&normal, game.d2r(), &first_m).unwrap(),
        Recovery::RolledBack
    );
    assert_eq!(fs::read(&info).unwrap(), original);
    ops::run(&normal, &migrate).unwrap();
    assert!(live.is_file());
    assert_eq!(server.hits().len(), before);
    assert_eq!(fs::read(&sidecar).unwrap(), b"local override");
    assert_eq!(fs::read(root.join(LOOT_FILTER)).unwrap(), filter);
    assert_eq!(fs::read(root.join(UNKNOWN_PLUGIN)).unwrap(), player);
    println!("Same-version loose migration: 0 payload bytes");

    ops::run(
        &normal,
        &req(OperationKind::Uninstall, &first, &first_m, Some(&first_m)),
    )
    .unwrap();
    let mut old = first_m.clone();
    old.display_version = "0.7.0-alpha".into();
    ops::run(&normal, &req(OperationKind::Install, &first, &old, None)).unwrap();
    assert!(live.is_dir());
    let upgrade = req(OperationKind::Update, &fourth, &fourth_m, Some(&old));
    let start = server.hits().len();
    let selected = ops::inspect(&normal, &upgrade).unwrap();
    assert_eq!(selected.packs.len(), 2);
    assert!(ops::run(&stopped, &upgrade).is_err());
    assert_eq!(
        ops::recover(&normal, game.d2r(), &fourth_m).unwrap(),
        Recovery::RolledBack
    );
    assert!(live.is_dir());
    ops::run(&normal, &upgrade).unwrap();
    let hits = server.hits();
    let requests = &hits[start..];
    assert_eq!(requests.len(), 2);
    let mut bytes = 0;
    for group in ["layouts", "art-act1"] {
        assert!(requests.contains(&FixtureServer::pack_path(&fourth, group)));
        bytes += fourth_m
            .packs
            .iter()
            .find(|p| p.name == group)
            .unwrap()
            .archive
            .size;
    }
    assert_eq!(bytes, selected.plan.space.download);
    println!("Older loose upgrade: {bytes} payload bytes, retry: 0");
    assert!(live.is_file());
    assert_eq!(fs::read(&sidecar).unwrap(), b"local override");
}

/// Run explicitly against a locked test slot and a private copy of the release
/// manifests. Packs are served from disk over HTTPS to exercise the real download
/// and cache paths. The slot must already have the expected loader.
#[test]
#[ignore = "requires a locked Slot2–5 and release-scale packs"]
fn release_scale_slot() {
    use resurrected_launcher_lib::{
        contract::{GameLocation, GameStore},
        game::{
            launch,
            readiness::{self, BuildHashCache, Facts},
            SystemGameHost,
        },
    };
    use std::{
        sync::atomic::{AtomicU64, Ordering},
        time::{Duration, Instant},
    };

    let var = |n| std::env::var(n).unwrap_or_else(|_| panic!("set {n}"));
    let d2r = fs::canonicalize(var("PD2R_PACK_SLOT")).unwrap();
    assert!(matches!(
        d2r.file_name().unwrap().to_str().unwrap(),
        "Slot2" | "Slot3" | "Slot4" | "Slot5"
    ));
    let state = Mutex::new(StateStore::open(Path::new(&var("PD2R_PACK_STATE"))));
    let target_bytes = fs::read(var("PD2R_PACK_TARGET")).unwrap();
    let mut target = ReleaseManifest::parse(&target_bytes).unwrap();
    let installed_path = std::env::var_os("PD2R_PACK_INSTALLED").map(PathBuf::from);
    let installed = installed_path.map(|p| ReleaseManifest::parse(&fs::read(p).unwrap()).unwrap());
    let action = var("PD2R_PACK_ACTION");
    if action == "play" {
        let host = SystemGameHost;
        let location = GameLocation {
            build: resurrected_launcher_lib::game::GameHost::product_version(
                &host,
                &d2r.join("D2R.exe"),
            )
            .unwrap()
            .unwrap(),
            path: d2r,
            store: GameStore::Unknown,
        };
        let root = location.path.join(target.install_root.as_str());
        let receipt = state
            .lock()
            .unwrap()
            .installed_release(&target.product_id)
            .unwrap()
            .clone();
        assert_eq!(receipt.manifest_sha256, sha256(&target_bytes));
        assert!(receipt.packed_archive.is_some());
        let ready = readiness::assess(
            &Facts {
                location: Some(&location),
                installed: Some(&target),
                recommended: Some(&target),
                recovery_pending: false,
                unverified: !receipt.verified,
                running: &[],
            },
            &BuildHashCache::default(),
            &host,
        )
        .unwrap();
        assert!(root.join(MPQ).is_file());
        let game = launch::play(&location, &target, &ready, &host).unwrap();
        println!("Play spawned PID {}", game.pid);
        return;
    }
    let server = FixtureServer::start();
    let pack_dir = PathBuf::from(var("PD2R_PACK_DIR"));
    for pack in &mut target.packs {
        let name = pack.archive.url.rsplit('/').next().unwrap();
        let route = format!("/{name}");
        let file = pack_dir.join(name);
        assert_eq!(fs::metadata(&file).unwrap().len(), pack.archive.size);
        server.route(&route, Reply::File(file));
        pack.archive.url = server.url(&route);
    }
    let downloader = Downloader::with_tls(server.tls_config());
    let seven_zip = seven_zip();
    let cancel = AtomicBool::new(false);
    let crash = FailAt {
        boundary: Boundary::StagedMovedToLive,
        point: FaultPoint::AfterStep,
    };
    let env = Env {
        downloader: &downloader,
        seven_zip: &seven_zip,
        state: &state,
        host: &SystemHost,
        injector: if action == "interrupt" {
            &crash
        } else {
            &NoFaults
        },
        cancel: &cancel,
    };
    let req = Request {
        kind: if action == "adopt" {
            OperationKind::Adopt
        } else if installed.is_some() {
            OperationKind::Update
        } else {
            OperationKind::Install
        },
        d2r: &d2r,
        release: &target,
        release_sha256: sha256(&target_bytes),
        installed: installed.as_ref(),
        earlier: &[],
        consent_clean_install: false,
    };
    let start = Instant::now();
    let free = SystemHost.free_space(&d2r).unwrap();
    let lowest = AtomicU64::new(free);
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                lowest.fetch_min(SystemHost.free_space(&d2r).unwrap(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let result = if action == "recover" {
            ops::recover(&env, &d2r, &target).map(|r| format!("{r:?}"))
        } else {
            ops::run(&env, &req).map(|r| format!("{:?}", r.kind))
        };
        done.store(true, Ordering::Relaxed);
        match action.as_str() {
            "interrupt" => assert!(result.is_err(), "{result:?}"),
            "recover" => assert_eq!(result.unwrap(), "RolledBack"),
            "install" | "update" | "adopt" => {
                println!("{:?}", result.unwrap());
            }
            _ => panic!("invalid action {action}"),
        }
    });
    let log = state.lock().unwrap().log_path();
    let log = fs::read_to_string(log).unwrap_or_default();
    for line in log
        .lines()
        .rev()
        .filter(|s| s.contains("Packed MPQ"))
        .take(2)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        println!("{line}");
    }
    let installed_bytes = fs::metadata(d2r.join(target.install_root.as_str()).join(MPQ))
        .map(|m| m.len())
        .unwrap_or(0);
    let hits = server.hits();
    let requested: u64 = hits
        .iter()
        .map(|h| {
            target
                .packs
                .iter()
                .find(|p| p.archive.url.ends_with(h))
                .unwrap()
                .archive
                .size
        })
        .sum();
    println!("{action}: {} pack requests, {requested} download bytes, {installed_bytes} live MPQ bytes, {} peak extra disk bytes, {:.3}s total",
             hits.len(), free.saturating_sub(lowest.load(Ordering::Relaxed)), start.elapsed().as_secs_f64());
}
