//! Alpha League from Standard's verified files (#352): `alpha::derive_manifest`
//! turns the installed Standard release into the Alpha release, and a fresh Alpha
//! install takes every file Standard has with the release's bytes, loose or from its
//! packed MPQ, downloading only the packs holding the rest. Standard stays untouched
//! and its player files never reach Alpha.

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

use resurrected_launcher_lib::alpha::{self, check_release, preflight, Refusal, ALPHA_MODINFO};
use resurrected_launcher_lib::catalog::ReleaseManifest;
use resurrected_launcher_lib::contract::{NoFaults, OperationKind, ProductId, Readiness};
use resurrected_launcher_lib::install::download::Downloader;
use resurrected_launcher_lib::install::ops::{self, Env};
use resurrected_launcher_lib::install::plan::Request;
use resurrected_launcher_lib::install::preflight::SystemHost;
use resurrected_launcher_lib::state::{InstalledRelease, StateStore};
use support::*;

fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn go(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let rel = format!("{prefix}/{}", e.file_name().to_string_lossy());
            if e.file_type().unwrap().is_dir() {
                go(&e.path(), &rel, out);
            } else {
                out.insert(rel, fs::read(e.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    go(dir, "", &mut out);
    out
}

#[test]
fn derived_alpha_release_passes_check_release_for_schema_3_and_4() {
    let mut three: serde_json::Value =
        serde_json::from_slice(&release(PD2R_REAL_LAYOUT).manifest_json).unwrap();
    three["display_version"] = serde_json::json!("0.8.1");
    let three = serde_json::to_vec(&three).unwrap();
    for standard in [
        three,
        real_layout_packs(false).manifest_json,
        real_layout_packs(true).manifest_json,
    ] {
        let source = ReleaseManifest::parse(&standard).unwrap();
        let (derived, bytes) = alpha::derive_manifest(&standard).unwrap();
        check_release(&derived, &source).unwrap();
        assert_eq!(derived.release_id, "pd2r-alpha-0.8.1");
        assert_eq!(derived.saves.folder.as_str(), "PD2RLeague");
        assert!(derived.compatibility.required_settings.is_empty());
        assert_eq!(
            alpha::derive_manifest(&standard).unwrap().1,
            bytes,
            "deterministic"
        );
        // Every download is Standard's own asset.
        assert_eq!(
            derived.packs.iter().map(|p| &p.archive).collect::<Vec<_>>(),
            source.packs.iter().map(|p| &p.archive).collect::<Vec<_>>()
        );
    }
    let league = release(PD2R_LEAGUE_1).manifest_json;
    assert!(
        alpha::derive_manifest(&league).is_err(),
        "not a Standard release"
    );
}

struct Rig {
    game: DisposableGame,
    server: FixtureServer,
    state: Mutex<StateStore>,
    _state_dir: tempfile::TempDir,
    downloader: Downloader,
    seven_zip: resurrected_launcher_lib::install::extract::SevenZip,
    cancel: AtomicBool,
}

impl Rig {
    fn new() -> Self {
        let server = FixtureServer::start();
        let state_dir = tempfile::tempdir().unwrap();
        Rig {
            game: DisposableGame::new(),
            downloader: Downloader::with_tls(server.tls_config()),
            server,
            state: Mutex::new(StateStore::open(state_dir.path())),
            _state_dir: state_dir,
            seven_zip: seven_zip(),
            cancel: AtomicBool::new(false),
        }
    }

    fn env(&self) -> Env<'_> {
        Env {
            downloader: &self.downloader,
            seven_zip: &self.seven_zip,
            state: &self.state,
            host: &SystemHost,
            injector: &NoFaults,
            cancel: &self.cancel,
        }
    }

    fn record(&self, id: &str) -> Option<InstalledRelease> {
        self.state
            .lock()
            .unwrap()
            .installed_release(&ProductId(id.into()))
            .cloned()
    }

    /// Installs `standard` and returns its served manifest and root.
    fn standard(&self, standard: &FixtureRelease) -> (ReleaseManifest, std::path::PathBuf) {
        let manifest = self.server.serve_packs(standard);
        self.game.product_root(standard);
        ops::run(
            &self.env(),
            &Request {
                kind: OperationKind::Install,
                d2r: self.game.d2r(),
                release: &manifest,
                release_sha256: sha256(&standard.manifest_json),
                installed: None,
                earlier: &[],
                consent_clean_install: false,
            },
        )
        .unwrap();
        (
            manifest,
            self.game.d2r().join("mods").join("PD2Resurrected"),
        )
    }

    /// Installs the Alpha release derived from `standard`, seeded from its
    /// installation, and returns the Alpha manifest and the pack paths fetched.
    fn alpha(
        &self,
        standard: &FixtureRelease,
        served: &ReleaseManifest,
    ) -> (ReleaseManifest, Vec<String>) {
        self.alpha_with_host(standard, served, &SystemHost)
    }

    fn alpha_with_host(
        &self,
        standard: &FixtureRelease,
        served: &ReleaseManifest,
        host: &dyn resurrected_launcher_lib::install::preflight::Host,
    ) -> (ReleaseManifest, Vec<String>) {
        let (mut manifest, bytes) = alpha::derive_manifest(&standard.manifest_json).unwrap();
        for (a, s) in manifest.packs.iter_mut().zip(&served.packs) {
            a.archive = s.archive.clone();
        }
        let seed = alpha::seed(&self.state, self.game.d2r(), served)
            .unwrap()
            .expect("Standard is installed and verified");
        let root = self.game.d2r().join(manifest.install_root.as_str());
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join(resurrected_launcher_lib::contract::DISPOSABLE_SENTINEL),
            b"",
        )
        .unwrap();
        let before = self.server.hits().len();
        let env = Env {
            downloader: &self.downloader,
            seven_zip: &self.seven_zip,
            state: &self.state,
            host,
            injector: &NoFaults,
            cancel: &self.cancel,
        };
        ops::run_seeded(
            &env,
            &Request {
                kind: OperationKind::Install,
                d2r: self.game.d2r(),
                release: &manifest,
                release_sha256: sha256(&bytes),
                installed: None,
                earlier: &[],
                consent_clean_install: false,
            },
            Some(&seed),
        )
        .unwrap();
        (manifest, self.server.hits()[before..].to_vec())
    }

    /// The production preflight passes every check up to the loader identity,
    /// which the fixture's loader files fail.
    fn preflight(&self, alpha: &ReleaseManifest, standard: &ReleaseManifest) -> Refusal {
        let d2r = self.game.d2r();
        fs::write(d2r.join("D2RLoader.exe"), b"fixture loader exe").unwrap();
        fs::write(d2r.join("D2RCore.dll"), b"fixture loader core").unwrap();
        let config = d2r.join("d2rloader").join("config");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("d2rloader.toml"), "[d2rloader]\n").unwrap();
        preflight(d2r, alpha, standard, &Readiness::Ready, &self.state).unwrap_err()
    }
}

fn alpha_root(rig: &Rig) -> std::path::PathBuf {
    rig.game.d2r().join("mods").join("PD2RLeague")
}

#[cfg(all(windows, feature = "packed-mpq"))]
#[test]
fn packed_standard_seeds_packed_alpha_without_a_download() {
    let rig = Rig::new();
    let standard = real_layout_packs(true);
    let (served, standard_root) = rig.standard(&standard);
    assert!(standard_root.join("PD2Resurrected.mpq").is_file());
    let player = add_unknown_plugin(&standard_root);
    let standard_before = tree(&standard_root);
    let standard_record = rig.record("pd2r");

    let (manifest, fetched) = rig.alpha(&standard, &served);
    assert_eq!(
        fetched,
        Vec::<String>::new(),
        "every byte came from Standard"
    );
    let root = alpha_root(&rig);
    assert!(root.join("PD2RLeague.mpq").is_file(), "packed");
    assert!(!root.join("PD2Resurrected.mpq").exists());
    assert_eq!(fs::read(root.join("modinfo.json")).unwrap(), ALPHA_MODINFO);
    assert!(
        !root.join(UNKNOWN_PLUGIN).exists(),
        "{player:?} stays Standard's"
    );
    assert!(rig.record("pd2r-alpha").unwrap().packed_archive.is_some());
    assert_eq!(tree(&standard_root), standard_before, "Standard untouched");
    assert_eq!(rig.record("pd2r"), standard_record);

    // Preflight reads modinfo.json from inside PD2RLeague.mpq.
    let refusal = rig.preflight(&manifest, &served);
    assert!(
        matches!(refusal, Refusal::LoaderUnsupported(_)),
        "{refusal:?}"
    );

    // Log proves copy-and-patch fast path ran (no full repack).
    let log = fs::read_to_string(rig.state.lock().unwrap().log_path()).unwrap();
    assert!(
        log.contains("mode=copy-and-patch"),
        "expected copy-and-patch fast path in log:\n{log}"
    );

    // Standard MPQ must NOT be hard-linked to the Alpha MPQ.
    let mpq = root.join("PD2RLeague.mpq");
    let std_mpq = standard_root.join("PD2Resurrected.mpq");
    let links = std::process::Command::new("fsutil")
        .args(["hardlink", "list"])
        .arg(&std_mpq)
        .output()
        .expect("run fsutil hardlink list");
    assert!(links.status.success(), "{links:?}");
    let link_lines: Vec<_> = String::from_utf8_lossy(&links.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();
    assert_eq!(
        link_lines.len(),
        1,
        "Standard MPQ must not be hard-linked: {link_lines:?}"
    );

    // A changed MPQ refuses Alpha before the loader is looked at and leaves Standard untouched.
    let original = fs::read(&mpq).unwrap();
    let mut changed = original.clone();
    *changed.last_mut().unwrap() ^= 1;
    fs::write(&mpq, &changed).unwrap();
    assert_eq!(tree(&standard_root), standard_before, "mutation isolated");
    assert_eq!(
        preflight(
            rig.game.d2r(),
            &manifest,
            &served,
            &Readiness::Ready,
            &rig.state
        ),
        Err(Refusal::MissingFile("PD2RLeague.mpq".into()))
    );
}

#[cfg(all(windows, feature = "packed-mpq"))]
#[test]
fn packed_seed_falls_back_to_repack_when_standard_mpq_is_absent_unverified_or_corrupt() {
    // 1. Absent Standard MPQ -> downloads packs and uses full repack.
    {
        let rig = Rig::new();
        let standard = real_layout_packs(true);
        let (served, standard_root) = rig.standard(&standard);
        fs::remove_file(standard_root.join("PD2Resurrected.mpq")).unwrap();

        let (manifest, fetched) = rig.alpha(&standard, &served);
        assert!(!fetched.is_empty(), "absent Standard MPQ must fetch packs");
        let log = fs::read_to_string(rig.state.lock().unwrap().log_path()).unwrap();
        assert!(log.contains("mode=repack"), "expected repack:\n{log}");
        assert!(!log.contains("mode=copy-and-patch"));
        let refusal = rig.preflight(&manifest, &served);
        assert!(matches!(refusal, Refusal::LoaderUnsupported(_)));
    }

    // 2. Unverified Standard record -> alpha::seed returns None.
    {
        let rig = Rig::new();
        let standard = real_layout_packs(true);
        let (served, _standard_root) = rig.standard(&standard);
        rig.state
            .lock()
            .unwrap()
            .mark_unverified(&ProductId("pd2r".into()))
            .unwrap();
        assert!(alpha::seed(&rig.state, rig.game.d2r(), &served)
            .unwrap()
            .is_none());
    }

    // 3. Corrupt/tampered Standard MPQ (receipt mismatch) -> downloads packs and uses full repack,
    //    leaving Standard untouched.
    {
        let rig = Rig::new();
        let standard = real_layout_packs(true);
        let (served, standard_root) = rig.standard(&standard);
        let std_mpq = standard_root.join("PD2Resurrected.mpq");
        let mut tampered = fs::read(&std_mpq).unwrap();
        *tampered.last_mut().unwrap() ^= 1;
        fs::write(&std_mpq, &tampered).unwrap();
        let standard_before = tree(&standard_root);

        let (manifest, fetched) = rig.alpha(&standard, &served);
        assert!(!fetched.is_empty(), "corrupt Standard MPQ must fetch packs");
        let log = fs::read_to_string(rig.state.lock().unwrap().log_path()).unwrap();
        assert!(log.contains("mode=repack"), "expected repack:\n{log}");
        assert!(!log.contains("mode=copy-and-patch"));
        assert_eq!(tree(&standard_root), standard_before, "Standard untouched");
        let refusal = rig.preflight(&manifest, &served);
        assert!(matches!(refusal, Refusal::LoaderUnsupported(_)));
    }

    // 4. Cancelled packed seeded install leaves Standard unchanged and Alpha unactivated.
    {
        let rig = Rig::new();
        let standard = real_layout_packs(true);
        let (served, standard_root) = rig.standard(&standard);
        let standard_before = tree(&standard_root);
        let standard_record = rig.record("pd2r");

        let (mut manifest, bytes) = alpha::derive_manifest(&standard.manifest_json).unwrap();
        for (a, s) in manifest.packs.iter_mut().zip(&served.packs) {
            a.archive = s.archive.clone();
        }
        let seed = alpha::seed(&rig.state, rig.game.d2r(), &served)
            .unwrap()
            .unwrap();
        let root = rig.game.d2r().join(manifest.install_root.as_str());
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join(resurrected_launcher_lib::contract::DISPOSABLE_SENTINEL),
            b"",
        )
        .unwrap();
        rig.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let err = ops::run_seeded(
            &rig.env(),
            &Request {
                kind: OperationKind::Install,
                d2r: rig.game.d2r(),
                release: &manifest,
                release_sha256: sha256(&bytes),
                installed: None,
                earlier: &[],
                consent_clean_install: false,
            },
            Some(&seed),
        )
        .unwrap_err();
        assert_eq!(
            err.code,
            resurrected_launcher_lib::contract::ErrorCode::Cancelled
        );
        assert!(!root.join("PD2RLeague.mpq").exists());
        assert!(rig.record("pd2r-alpha").is_none());
        assert_eq!(tree(&standard_root), standard_before, "Standard untouched");
        assert_eq!(rig.record("pd2r"), standard_record);
    }
}

#[cfg(all(windows, feature = "packed-mpq"))]
#[test]
fn packed_seed_falls_back_to_repack_when_seed_manifest_differs_in_member_set() {
    let rig = Rig::new();
    let standard = real_layout_packs(true);
    let (served, standard_root) = rig.standard(&standard);
    let standard_before = tree(&standard_root);
    // Drop a member from a copy of the seed manifest so member counts differ.
    let mut mismatched = served.clone();
    let files: Vec<_> = mismatched
        .inventory
        .files()
        .iter()
        .filter(|f| !f.path.as_str().ends_with("armor.txt"))
        .cloned()
        .collect();
    mismatched.inventory = resurrected_launcher_lib::contract::ExpectedInventory::new(
        files,
        mismatched.inventory.empty_dirs().to_vec(),
    )
    .unwrap();
    let std_rec = rig.record("pd2r").unwrap();
    let seed = resurrected_launcher_lib::install::reuse::Seed {
        root: standard_root.clone(),
        manifest: &mismatched,
        packed: std_rec.packed_archive,
        fixed: [
            ("modinfo.json".to_owned(), ALPHA_MODINFO),
            ("PD2RLeague.mpq/modinfo.json".to_owned(), ALPHA_MODINFO),
        ]
        .into(),
    };
    let (mut manifest, bytes) = alpha::derive_manifest(&standard.manifest_json).unwrap();
    for (a, s) in manifest.packs.iter_mut().zip(&served.packs) {
        a.archive = s.archive.clone();
    }
    let root = rig.game.d2r().join(manifest.install_root.as_str());
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join(resurrected_launcher_lib::contract::DISPOSABLE_SENTINEL),
        b"",
    )
    .unwrap();
    let before = rig.server.hits().len();
    ops::run_seeded(
        &rig.env(),
        &Request {
            kind: OperationKind::Install,
            d2r: rig.game.d2r(),
            release: &manifest,
            release_sha256: sha256(&bytes),
            installed: None,
            earlier: &[],
            consent_clean_install: false,
        },
        Some(&seed),
    )
    .unwrap();
    assert!(
        rig.server.hits().len() > before,
        "missing member in seed manifest fetches its pack"
    );
    let log = fs::read_to_string(rig.state.lock().unwrap().log_path()).unwrap();
    assert!(log.contains("mode=repack"), "expected repack:\n{log}");
    assert!(!log.contains("mode=copy-and-patch"));
    assert_eq!(tree(&standard_root), standard_before, "Standard untouched");
    let refusal = rig.preflight(&manifest, &served);
    assert!(matches!(refusal, Refusal::LoaderUnsupported(_)));
}

#[cfg(all(windows, feature = "packed-mpq"))]
#[test]
fn fast_path_failure_triggers_seed_fallback_fill_deferred_and_repack() {
    use resurrected_launcher_lib::install::preflight::Host;
    use std::io;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    struct FailStagingOnce(AtomicBool);
    impl Host for FailStagingOnce {
        fn free_space(&self, dir: &Path) -> io::Result<u64> {
            if dir.to_string_lossy().ends_with(".resurrected-staging")
                && !self.0.swap(true, Ordering::Relaxed)
            {
                return Err(io::Error::other("injected staging check failure"));
            }
            SystemHost.free_space(dir)
        }
        fn processes_using(&self, paths: &[PathBuf]) -> Vec<String> {
            SystemHost.processes_using(paths)
        }
    }

    let rig = Rig::new();
    let standard = real_layout_packs(true);
    let (served, standard_root) = rig.standard(&standard);
    let standard_before = tree(&standard_root);
    let standard_record = rig.record("pd2r");

    let host = FailStagingOnce(AtomicBool::new(false));
    let (manifest, fetched) = rig.alpha_with_host(&standard, &served, &host);
    assert!(
        host.0.load(Ordering::Relaxed),
        "injected fast-path failure must have fired"
    );
    assert_eq!(
        fetched,
        Vec::<String>::new(),
        "deferred members must be unpacked locally from Standard, not downloaded"
    );
    let log = fs::read_to_string(rig.state.lock().unwrap().log_path()).unwrap();
    assert!(
        log.contains("Seeded MPQ copy-and-patch failed, falling back to full repack:"),
        "expected SeedFallback log entry:\n{log}"
    );
    assert!(log.contains("mode=repack"), "expected repack:\n{log}");
    assert!(
        !log.contains("mode=copy-and-patch"),
        "must not report copy-and-patch on fallback:\n{log}"
    );
    assert!(alpha_root(&rig).join("PD2RLeague.mpq").is_file());
    assert!(rig.record("pd2r-alpha").unwrap().packed_archive.is_some());
    assert_eq!(tree(&standard_root), standard_before, "Standard untouched");
    assert_eq!(rig.record("pd2r"), standard_record);
    let refusal = rig.preflight(&manifest, &served);
    assert!(matches!(refusal, Refusal::LoaderUnsupported(_)));
}

#[cfg(all(windows, feature = "packed-mpq"))]
#[test]
fn low_space_on_seeded_install_falls_back_through_seed_fallback_to_loose_files() {
    use resurrected_launcher_lib::install::preflight::Host;
    use std::io;
    use std::path::PathBuf;

    struct NoRoomForMpq;
    impl Host for NoRoomForMpq {
        fn free_space(&self, dir: &Path) -> io::Result<u64> {
            Ok(if dir.to_string_lossy().ends_with(".resurrected-staging") {
                0
            } else {
                u64::MAX
            })
        }
        fn processes_using(&self, _: &[PathBuf]) -> Vec<String> {
            Vec::new()
        }
    }

    let rig = Rig::new();
    let standard = real_layout_packs(true);
    let (served, standard_root) = rig.standard(&standard);
    let standard_before = tree(&standard_root);
    let standard_record = rig.record("pd2r");

    let (manifest, fetched) = rig.alpha_with_host(&standard, &served, &NoRoomForMpq);
    assert_eq!(
        fetched,
        Vec::<String>::new(),
        "fill_deferred must supply deferred members for loose fallback"
    );
    let log = fs::read_to_string(rig.state.lock().unwrap().log_path()).unwrap();
    assert!(
        log.contains("Seeded MPQ copy-and-patch failed, falling back to full repack:"),
        "expected SeedFallback log entry:\n{log}"
    );
    assert!(
        log.contains("Packing failed, using verified loose files:"),
        "expected LooseFallback log entry:\n{log}"
    );
    assert!(
        alpha_root(&rig)
            .join("PD2RLeague.mpq")
            .join("modinfo.json")
            .is_file(),
        "Alpha must fall back to verified loose files"
    );
    assert!(rig.record("pd2r-alpha").unwrap().packed_archive.is_none());
    assert_eq!(tree(&standard_root), standard_before, "Standard untouched");
    assert_eq!(rig.record("pd2r"), standard_record);
    let refusal = rig.preflight(&manifest, &served);
    assert!(matches!(refusal, Refusal::LoaderUnsupported(_)));
}

#[test]
fn loose_standard_seeds_alpha_without_a_download() {
    let rig = Rig::new();
    let standard = real_layout_packs(false);
    let (served, standard_root) = rig.standard(&standard);
    assert!(standard_root.join("PD2Resurrected.mpq").is_dir());
    add_unknown_plugin(&standard_root);
    let standard_before = tree(&standard_root);

    let (manifest, fetched) = rig.alpha(&standard, &served);
    assert_eq!(fetched, Vec::<String>::new());
    let root = alpha_root(&rig);
    for f in manifest.inventory.files() {
        let rel = f.path.as_str();
        let want = match rel {
            "modinfo.json" | "PD2RLeague.mpq/modinfo.json" => ALPHA_MODINFO.to_vec(),
            _ => standard.payload[&rel.replace("PD2RLeague.mpq/", "PD2Resurrected.mpq/")].clone(),
        };
        assert_eq!(fs::read(root.join(rel)).unwrap(), want, "{rel}");
    }
    assert!(!root.join(UNKNOWN_PLUGIN).exists());
    assert_eq!(tree(&standard_root), standard_before, "Standard untouched");
    let refusal = rig.preflight(&manifest, &served);
    assert!(
        matches!(refusal, Refusal::LoaderUnsupported(_)),
        "{refusal:?}"
    );
}

#[test]
fn changed_or_missing_standard_files_are_fetched_not_copied() {
    let rig = Rig::new();
    let standard = real_layout_packs(false);
    let (served, standard_root) = rig.standard(&standard);
    let config = "d2rloader/config/d2rloader.toml";
    let edited = b"[d2rcore.save_format]\nmode = \"extended\"\n# player edit\n";
    fs::write(standard_root.join(config), edited).unwrap();
    let armor = "PD2Resurrected.mpq/data/global/excel/armor.txt";
    fs::remove_file(standard_root.join(armor)).unwrap();

    let (manifest, mut fetched) = rig.alpha(&standard, &served);
    fetched.sort();
    let mut expected = vec![
        FixtureServer::pack_path(&standard, "config"),
        FixtureServer::pack_path(&standard, "data"),
    ];
    expected.sort();
    assert_eq!(fetched, expected, "core came from Standard");
    let root = alpha_root(&rig);
    assert_eq!(
        fs::read(root.join(config)).unwrap(),
        standard.payload[config]
    );
    assert_eq!(
        fs::read(root.join("PD2RLeague.mpq/data/global/excel/armor.txt")).unwrap(),
        standard.payload[armor]
    );
    assert_eq!(
        fs::read(standard_root.join(config)).unwrap(),
        edited,
        "Standard untouched"
    );
    assert!(!standard_root.join(armor).exists());
    let refusal = rig.preflight(&manifest, &served);
    assert!(
        matches!(refusal, Refusal::LoaderUnsupported(_)),
        "{refusal:?}"
    );
}
