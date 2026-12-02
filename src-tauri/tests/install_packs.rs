//! Schema-4 pack releases (#295) end to end: install, update and repair download
//! only the content-addressed packs that hold missing or changed managed files,
//! verify each before anything is applied, and never fetch the complete archive.
//! Real 7z packs ([`support::pack_release`]), the fixture HTTPS server and
//! disposable installations, as in `install_ops.rs`.

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use resurrected_launcher_lib::catalog::ReleaseManifest;
use resurrected_launcher_lib::contract::{
    Boundary, ErrorCode, FailAt, FaultInjector, FaultPoint, InjectedFault, LauncherError, NoFaults,
    OperationKind, DISPOSABLE_SENTINEL,
};
use resurrected_launcher_lib::install::download::{self, Downloader};
use resurrected_launcher_lib::install::extract::SevenZip;
use resurrected_launcher_lib::install::ops::{self, Env, Report};
use resurrected_launcher_lib::install::plan::{Inspection, Request};

use resurrected_launcher_lib::install::preflight::SystemHost;
use resurrected_launcher_lib::install::transaction::Recovery;
use resurrected_launcher_lib::state::StateStore;
use support::*;

use OperationKind::*;

const SAVE: &str = "save/Hero.d2s";

type Tree = BTreeMap<String, Option<Vec<u8>>>;

/// Records the last byte progress the operation reported (unpacking ends on the
/// same total as the download: the packs' bytes).
#[derive(Default)]
struct Progress(Mutex<Option<(u64, u64)>>);

impl FaultInjector for Progress {
    fn check(&self, _: Boundary, _: FaultPoint) -> Result<(), InjectedFault> {
        Ok(())
    }

    fn bytes(&self, done: u64, total: u64) {
        *self.0.lock().unwrap() = Some((done, total));
    }
}

struct Rig {
    game: DisposableGame,
    server: FixtureServer,
    downloader: Downloader,
    seven_zip: SevenZip,
    _state_dir: tempfile::TempDir,
    state: Mutex<StateStore>,
    cancel: AtomicBool,
}

impl Rig {
    fn new() -> Self {
        let server = FixtureServer::start();
        let state_dir = tempfile::tempdir().unwrap();
        // Files written by the test are recorded at once, not after the racy window.
        download::record_fresh_files_in_this_thread(true);
        Self {
            game: DisposableGame::new(),
            downloader: Downloader::with_tls(server.tls_config()),
            server,
            seven_zip: seven_zip(),
            state: Mutex::new(StateStore::open(state_dir.path())),
            _state_dir: state_dir,
            cancel: AtomicBool::new(false),
        }
    }

    fn env<'a>(&'a self, injector: &'a dyn FaultInjector) -> Env<'a> {
        Env {
            downloader: &self.downloader,
            seven_zip: &self.seven_zip,
            state: &self.state,
            host: &SystemHost,
            injector,
            cancel: &self.cancel,
        }
    }

    /// A pack release served by this rig.
    fn packs(&self, id: &str) -> (FixtureRelease, ReleaseManifest) {
        let release = pack_release(id);
        let manifest = self.server.serve_packs(&release);
        (release, manifest)
    }

    /// A schema-3 release served by this rig.
    fn legacy(&self, name: &str) -> (FixtureRelease, ReleaseManifest) {
        let release = release(name);
        let mut manifest = release.manifest.clone();
        manifest.archive = self.server.serve(&release);
        (release, manifest)
    }

    fn request<'a>(
        &'a self,
        kind: OperationKind,
        release: &FixtureRelease,
        manifest: &'a ReleaseManifest,
        installed: Option<&'a ReleaseManifest>,
    ) -> Request<'a> {
        Request {
            kind,
            d2r: self.game.d2r(),
            release: manifest,
            release_sha256: sha256(&release.manifest_json),
            installed,
            earlier: &[],
            history: &[],
            acknowledge_save_breaking: false,
            consent_clean_install: false,
        }
    }

    /// Runs `req` from a clean hit log; returns the report and the 7z paths requested.
    fn run(&self, req: &Request) -> (Result<Report, LauncherError>, Vec<String>) {
        self.run_with(&NoFaults, req)
    }

    fn run_with(
        &self,
        injector: &dyn FaultInjector,
        req: &Request,
    ) -> (Result<Report, LauncherError>, Vec<String>) {
        let before = self.server.hits().len();
        let result = ops::run(&self.env(injector), req);
        let hits = self.server.hits()[before..]
            .iter()
            .filter(|h| h.ends_with(".7z"))
            .cloned()
            .collect();
        (result, hits)
    }

    fn installed_release(&self) -> Option<String> {
        let state = self.state.lock().unwrap();
        state
            .installed_releases()
            .iter()
            .find(|r| r.product_id.0 == "pd2r")
            .map(|r| r.release_id.clone())
    }

    fn root(&self, release: &FixtureRelease) -> PathBuf {
        resurrected_launcher_lib::install::plan::product_root(self.game.d2r(), &release.manifest)
    }

    /// Installs `id` from scratch.
    fn install(&self, id: &str) -> (FixtureRelease, ReleaseManifest) {
        let (r, m) = if id.starts_with("pd2r-packs") {
            self.packs(id)
        } else {
            self.legacy(id)
        };
        self.game.product_root(&r);
        self.run(&self.request(Install, &r, &m, None)).0.unwrap();
        (r, m)
    }
}

/// Server path and size of pack `name` of `release`.
fn pack(release: &FixtureRelease, name: &str) -> (String, u64) {
    let i = release
        .manifest
        .packs
        .iter()
        .position(|p| p.name == name)
        .unwrap_or_else(|| panic!("{} has no pack {name}", release.release_id()));
    (
        FixtureServer::pack_path(release, name),
        release.packs[i].len() as u64,
    )
}

/// The exact pack paths `names` of `release`, and their total bytes.
fn packs_of(release: &FixtureRelease, names: &[&str]) -> (Vec<String>, u64) {
    let packs: Vec<(String, u64)> = names.iter().map(|n| pack(release, n)).collect();
    let bytes = packs.iter().map(|p| p.1).sum();
    (packs.into_iter().map(|p| p.0).collect(), bytes)
}

fn tree(dir: &Path) -> Tree {
    fn go(dir: &Path, prefix: &str, out: &mut Tree) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if entry.file_type().unwrap().is_dir() {
                go(&entry.path(), &rel, out);
                out.insert(rel, None);
            } else {
                out.insert(rel, Some(fs::read(entry.path()).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    go(dir, "", &mut out);
    out
}

fn release_tree(release: &FixtureRelease) -> Tree {
    let mut out = BTreeMap::new();
    for (rel, bytes) in &release.payload {
        out = with_file(out, rel, bytes);
    }
    for d in release.manifest.inventory.empty_dirs() {
        out.insert(d.to_string(), None);
    }
    out.insert(DISPOSABLE_SENTINEL.to_owned(), Some(Vec::new()));
    out
}

fn with_file(mut t: Tree, rel: &str, bytes: &[u8]) -> Tree {
    for (i, _) in rel.match_indices('/') {
        t.insert(rel[..i].to_owned(), None);
    }
    t.insert(rel.to_owned(), Some(bytes.to_vec()));
    t
}

/// Player files every test keeps: a save, an unknown plugin and, when the product
/// is installed, an edited shipped default. Returns them as a tree overlay.
fn player_files(root: &Path, installed: bool) -> Tree {
    let mut t = BTreeMap::new();
    let save = b"character save, never converted";
    fs::create_dir_all(root.join("save")).unwrap();
    fs::write(root.join(SAVE), save).unwrap();
    t = with_file(t, SAVE, save);
    t = with_file(t, UNKNOWN_PLUGIN, &add_unknown_plugin(root));
    if installed {
        t = with_file(t, LOOT_FILTER, &edit_loot_filter(root));
    }
    t
}

fn overlay(mut base: Tree, player: &Tree) -> Tree {
    base.extend(player.clone());
    base
}

/// Nothing but the product root and the lock is left beside it.
fn assert_no_scratch(root: &Path) {
    let name = root.file_name().unwrap().to_str().unwrap().to_owned();
    let left: Vec<String> = fs::read_dir(root.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with(&name) && *n != name && *n != format!("{name}.resurrected-lock"))
        .collect();
    assert!(
        left.is_empty(),
        "scratch left beside the product root: {left:?}"
    );
}

/// The update `from -> to` downloads exactly `names` of `to`, reports their bytes as
/// the progress total, reproduces `to`'s inventory and keeps the player's files.
fn assert_update(rig: &Rig, from: &ReleaseManifest, to: &str, names: &[&str]) {
    let (r, m) = rig.packs(to);
    let root = rig.root(&r);
    let player = player_files(&root, true);
    let progress = Progress::default();
    let update = rig.request(Update, &r, &m, Some(from));
    let (insp, read) = reads(|| ops::inspect(&rig.env(&NoFaults), &update).unwrap());
    // #300: the installed-file record vouches for every file but the edited filter.
    assert_eq!(read, 1, "{to}: only the edited loot filter is read");
    let shown = insp.plan.space.download;

    let (report, hits) = rig.run_with(&progress, &update);

    let report = report.unwrap();
    let (want, bytes) = packs_of(&r, names);
    assert_eq!(
        shown, bytes,
        "{to}: the download size shown before starting"
    );
    assert_eq!(hits, want, "{to}");
    let reported = *progress.0.lock().unwrap();
    assert_eq!(reported, (bytes > 0).then_some((bytes, bytes)), "{to}");
    assert_eq!(tree(&root), overlay(release_tree(&r), &player), "{to}");
    assert_eq!(report.preserved.len(), 1, "{to}: the edited loot filter");
    assert_eq!(rig.installed_release().as_deref(), Some(to));
    assert_no_scratch(&root);
}

#[test]
fn fresh_install_of_a_pack_only_release_fetches_every_pack_once() {
    let rig = Rig::new();
    let (r1, m1) = rig.packs(PACK_1);
    let root = rig.game.product_root(&r1);
    let player = player_files(&root, false);
    let progress = Progress::default();

    let (report, hits) = rig.run_with(&progress, &rig.request(Install, &r1, &m1, None));

    report.unwrap();
    let (want, bytes) = packs_of(&r1, &["art-act1", "art-act2", "core", "layouts"]);
    assert_eq!(hits, want);
    assert_eq!(*progress.0.lock().unwrap(), Some((bytes, bytes)));
    assert_eq!(tree(&root), overlay(release_tree(&r1), &player));
    assert_eq!(rig.installed_release().as_deref(), Some(PACK_1));
    assert_no_scratch(&root);
}

#[test]
fn legacy_schema_3_install_upgrades_to_packs_without_its_unchanged_core() {
    let rig = Rig::new();
    let (_, m) = rig.install(PD2R_1);
    // PD2R_1's files are exactly pack `core`: only the new layouts and art come down.
    assert_update(&rig, &m, PACK_1, &["art-act1", "art-act2", "layouts"]);
}

#[test]
fn one_layout_edit_downloads_only_the_layouts_pack() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    assert_update(&rig, &m1, PACK_2, &["layouts"]);
}

#[test]
fn one_art_edit_downloads_only_that_art_pack() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (_, m2) = rig.packs(PACK_2);
    assert_update(&rig, &m1, PACK_2, &["layouts"]);
    assert_update(&rig, &m2, PACK_3, &["art-act1"]);
}

#[test]
fn skipped_version_fetches_a_pack_from_the_skipped_release_tag() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let r3 = pack_release(PACK_3);
    assert!(pack(&r3, "layouts")
        .0
        .starts_with(&format!("/pd2r/{PACK_2}/")));
    assert_update(&rig, &m1, PACK_3, &["art-act1", "layouts"]);
}

#[test]
fn no_op_update_downloads_nothing() {
    let rig = Rig::new();
    let (_, m3) = rig.install(PACK_3);
    assert_update(&rig, &m3, PACK_5, &[]);
}

#[test]
fn deleting_a_file_needs_no_download() {
    let rig = Rig::new();
    let (_, m3) = rig.install(PACK_3);
    assert_update(&rig, &m3, PACK_4, &[]);
    assert!(!rig.root(&pack_release(PACK_4)).join(ART_ACT2).exists());
}

#[test]
fn repair_of_one_damaged_file_downloads_only_its_pack() {
    let rig = Rig::new();
    let (r1, m1) = rig.install(PACK_1);
    let root = rig.root(&r1);
    let player = player_files(&root, true);
    fs::write(root.join(ART_ACT1), b"damaged").unwrap();

    let (report, hits) = rig.run(&rig.request(Repair, &r1, &m1, Some(&m1)));

    report.unwrap();
    assert_eq!(hits, packs_of(&r1, &["art-act1"]).0);
    assert_eq!(tree(&root), overlay(release_tree(&r1), &player));
    assert_no_scratch(&root);
}

#[test]
fn packs_back_to_schema_3_downloads_its_complete_archive() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.legacy(PD2R_2);
    let root = rig.root(&r2);
    let player = player_files(&root, true);

    let update = rig.request(Update, &r2, &m2, Some(&m1));
    assert_eq!(
        reads(|| ops::inspect(&rig.env(&NoFaults), &update).unwrap()).1,
        1
    );

    let (report, hits) = rig.run(&update);

    report.unwrap();
    assert_eq!(hits, [r2.archive_path()]);
    // The pack release's layouts and art are managed files PD2R_2 drops.
    assert_eq!(tree(&root), overlay(release_tree(&r2), &player));
    assert_eq!(rig.installed_release().as_deref(), Some(PD2R_2));
}

#[test]
fn crash_during_activation_rolls_back_and_the_retry_reuses_the_verified_pack() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    player_files(&root, true);
    let before = tree(&root);
    let crash = FailAt {
        boundary: Boundary::StagedMovedToLive,
        point: FaultPoint::AfterEntry(0),
    };
    let update = rig.request(Update, &r2, &m2, Some(&m1));

    let (result, hits) = rig.run_with(&crash, &update);
    assert!(result.is_err());
    assert_eq!(hits, packs_of(&r2, &["layouts"]).0);
    let recovered = ops::recover(&rig.env(&NoFaults), rig.game.d2r(), &m2).unwrap();
    assert_eq!(recovered, Recovery::RolledBack);
    assert_eq!(tree(&root), before);
    assert_eq!(rig.installed_release().as_deref(), Some(PACK_1));

    let insp = ops::inspect(&rig.env(&NoFaults), &update).unwrap();
    assert_eq!(
        insp.plan.space.download, 0,
        "a cached verified pack is not counted"
    );
    let (result, hits) = rig.run(&update);
    result.unwrap();
    assert_eq!(hits, Vec::<String>::new(), "the verified pack is reused");
    assert_eq!(rig.installed_release().as_deref(), Some(PACK_2));
    assert_no_scratch(&root);
}

/// #298: the shown figure trusts a cached pack by its size, so inspection never
/// re-hashes the cache; the download step still verifies it before staging.
#[test]
fn the_download_figure_checks_a_cached_pack_by_size_and_the_download_still_verifies_it() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    let layouts = &m2
        .packs
        .iter()
        .find(|p| p.name == "layouts")
        .unwrap()
        .archive;
    fs::create_dir_all(cache(&root)).unwrap();
    let cached = cache(&root).join(format!("{}.7z", layouts.sha256));
    fs::write(&cached, vec![0u8; layouts.size as usize]).unwrap();
    let update = rig.request(Update, &r2, &m2, Some(&m1));

    let insp = ops::inspect(&rig.env(&NoFaults), &update).unwrap();
    assert_eq!(insp.plan.space.download, 0, "a same-size cached pack");
    let (result, hits) = rig.run(&update);
    result.unwrap();
    assert_eq!(
        hits,
        packs_of(&r2, &["layouts"]).0,
        "its bytes failed SHA-256"
    );
    assert_eq!(rig.installed_release().as_deref(), Some(PACK_2));
    assert_no_scratch(&root);
}

#[test]
fn interrupted_download_retries_only_the_unfinished_pack() {
    let rig = Rig::new();
    let (r1, m1) = rig.packs(PACK_1);
    let root = rig.game.product_root(&r1);
    let player = player_files(&root, false);
    let before = tree(&root);
    let (core, size) = pack(&r1, "core");
    let body = r1.packs[m1.packs.iter().position(|p| p.name == "core").unwrap()].clone();
    rig.server.once(
        &core,
        Reply::Truncated {
            body,
            after: size as usize / 2,
        },
    );
    let install = rig.request(Install, &r1, &m1, None);

    let (result, hits) = rig.run(&install);
    assert!(result.is_err());
    assert_eq!(hits, packs_of(&r1, &["art-act1", "art-act2", "core"]).0);
    assert_eq!(tree(&root), before, "nothing applied");

    let (result, hits) = rig.run(&install);
    result.unwrap();
    assert_eq!(hits, packs_of(&r1, &["core", "layouts"]).0);
    assert_eq!(tree(&root), overlay(release_tree(&r1), &player));
    assert_no_scratch(&root);
}

#[test]
fn interrupted_extraction_recovers_and_the_retry_downloads_nothing() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r3, m3) = rig.packs(PACK_3);
    let root = rig.root(&r3);
    let player = player_files(&root, true);
    let before = tree(&root);
    let crash = FailAt {
        boundary: Boundary::Staged,
        point: FaultPoint::AfterStep,
    };
    let update = rig.request(Update, &r3, &m3, Some(&m1));

    let (result, hits) = rig.run_with(&crash, &update);
    assert!(result.is_err());
    assert_eq!(hits, packs_of(&r3, &["art-act1", "layouts"]).0);
    ops::recover(&rig.env(&NoFaults), rig.game.d2r(), &m3).unwrap();
    assert_eq!(tree(&root), before);

    let (result, hits) = rig.run(&update);
    result.unwrap();
    assert_eq!(hits, Vec::<String>::new());
    assert_eq!(tree(&root), overlay(release_tree(&r3), &player));
    assert_no_scratch(&root);
}

/// `manifest` with pack `name` replaced by `bytes` (size and SHA-256 matching, so
/// only the listing or the extracted hashes can refuse it).
fn with_hostile_pack(
    rig: &Rig,
    release: &FixtureRelease,
    manifest: &mut ReleaseManifest,
    name: &str,
    case: &str,
    bytes: Vec<u8>,
) {
    let i = manifest.packs.iter().position(|p| p.name == name).unwrap();
    let path = format!(
        "/hostile/{case}/{}/pack-{}.7z",
        release.release_id(),
        manifest.packs[i].content_id
    );
    manifest.packs[i].archive.size = bytes.len() as u64;
    manifest.packs[i].archive.sha256 = sha256(&bytes);
    manifest.packs[i].archive.url = rig.server.url(&path);
    rig.server.route(&path, Reply::Body(bytes));
}

fn layouts(release: &FixtureRelease) -> BTreeMap<String, Vec<u8>> {
    release
        .payload
        .iter()
        .filter(|(p, _)| p.contains("/tiles/"))
        .map(|(p, b)| (p.clone(), b.clone()))
        .collect()
}

#[test]
fn a_corrupt_missing_or_hostile_pack_fails_safely_and_never_falls_back_to_the_archive() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, served) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    player_files(&root, true);
    let before = tree(&root);
    let (layouts_path, _) = pack(&r2, "layouts");
    let i = served
        .packs
        .iter()
        .position(|p| p.name == "layouts")
        .unwrap();
    // A complete archive is listed too: the launcher must never select it.
    let mut with_archive = served.clone();
    let mut complete = served.packs[i].archive.clone();
    complete.url = rig.server.url("/pd2r/complete.7z");
    with_archive.archive = Some(complete);

    let mut extra = layouts(&r2);
    extra.insert(
        "PD2R.mpq/data/global/tiles/evil.ds1".into(),
        b"evil".to_vec(),
    );
    let mut missing = layouts(&r2);
    missing.pop_first();
    let mut wrong = layouts(&r2);
    wrong.values_mut().for_each(|b| b[0] ^= 1);
    let hostile: [(&str, Vec<u8>, ErrorCode); 4] = [
        (
            "extra",
            archive("PD2R", &extra, &[], None),
            ErrorCode::UnsafeArchiveEntry,
        ),
        (
            "missing",
            archive("PD2R", &missing, &[], None),
            ErrorCode::InventoryMismatch,
        ),
        (
            "traversal",
            archive("PD2R", &layouts(&r2), &[], Some(Malice::Traversal)),
            ErrorCode::UnsafeArchiveEntry,
        ),
        (
            "wrong-bytes",
            archive("PD2R", &wrong, &[], None),
            ErrorCode::InventoryMismatch,
        ),
    ];
    let mut cases: Vec<(String, ReleaseManifest, Option<ErrorCode>)> = Vec::new();
    rig.server
        .once(&layouts_path, Reply::WrongHash(r2.packs[i].clone()));
    cases.push(("corrupt".into(), with_archive.clone(), None));
    rig.server.once(&layouts_path, Reply::Status(404));
    cases.push(("404".into(), with_archive.clone(), None));
    for (name, bytes, code) in hostile {
        let mut m = with_archive.clone();
        with_hostile_pack(&rig, &r2, &mut m, "layouts", name, bytes);
        cases.push((name.into(), m, Some(code)));
    }

    for (name, m, code) in &cases {
        let (result, hits) = rig.run(&rig.request(Update, &r2, m, Some(&m1)));
        let e = result.expect_err(name);
        if let Some(code) = code {
            assert_eq!(e.code, *code, "{name}: {e:?}");
        }
        assert!(
            !hits.iter().any(|h| h.contains("complete")),
            "{name}: {hits:?}"
        );
        assert_eq!(hits.len(), 1, "{name}: only the layouts pack, {hits:?}");
        assert_eq!(tree(&root), before, "{name}: nothing applied");
        assert_eq!(rig.installed_release().as_deref(), Some(PACK_1), "{name}");
    }
    // The pack cache never holds an unverified file.
    let cache = PathBuf::from(format!("{}.resurrected-packs", root.display()));
    if cache.exists() {
        for e in fs::read_dir(&cache).unwrap() {
            let e = e.unwrap();
            let bytes = fs::read(e.path()).unwrap();
            let name = e.file_name().into_string().unwrap();
            assert_eq!(name, format!("{}.7z", sha256(&bytes)), "unverified {name}");
        }
    }

    // The genuine pack still installs afterwards.
    let (result, hits) = rig.run(&rig.request(Update, &r2, &served, Some(&m1)));
    result.unwrap();
    assert!(hits.is_empty() || hits == [layouts_path]);
    assert_no_scratch(&root);
}

#[test]
fn clean_install_reuses_matching_local_files_and_fetches_the_rest() {
    let rig = Rig::new();
    let (r1, m1) = rig.packs(PACK_1);
    let root = rig.game.product_root(&r1);
    // An unrecorded copy of PD2R_1 (pack `core`) plus a file no release lists.
    for (rel, bytes) in &release(PD2R_1).payload {
        fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
        fs::write(root.join(rel), bytes).unwrap();
    }
    fs::write(root.join("PD2R.mpq/data/global/tiles.ds1"), b"foreign").unwrap();
    let mut clean = rig.request(CleanInstall, &r1, &m1, None);
    clean.consent_clean_install = true;

    let (report, hits) = rig.run(&clean);

    report.unwrap();
    assert_eq!(hits, packs_of(&r1, &["art-act1", "art-act2", "layouts"]).0);
    assert_eq!(tree(&root), release_tree(&r1));
}

fn cache(root: &Path) -> PathBuf {
    PathBuf::from(format!("{}.resurrected-packs", root.display()))
}

#[test]
fn an_edited_shipped_default_inside_a_downloaded_pack_survives_update_and_repair() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    let player = player_files(&root, true);
    // A missing core file makes the update fetch `core`, which holds the edited filter.
    let armor = "PD2R.mpq/data/global/excel/armor.txt";
    fs::remove_file(root.join(armor)).unwrap();

    let (report, hits) = rig.run(&rig.request(Update, &r2, &m2, Some(&m1)));
    report.unwrap();
    assert_eq!(hits, packs_of(&r2, &["core", "layouts"]).0);
    assert_eq!(tree(&root), overlay(release_tree(&r2), &player));

    fs::write(root.join(armor), b"damaged").unwrap();
    let (report, hits) = rig.run(&rig.request(Repair, &r2, &m2, Some(&m2)));
    assert_eq!(report.unwrap().preserved.len(), 1, "the edited loot filter");
    assert_eq!(hits, packs_of(&r2, &["core"]).0);
    assert_eq!(tree(&root), overlay(release_tree(&r2), &player));
    assert_no_scratch(&root);
}

#[test]
fn a_failure_between_two_packs_extraction_applies_nothing_and_the_retry_reuses_the_first() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r3, good) = rig.packs(PACK_3);
    let root = rig.root(&r3);
    let player = player_files(&root, true);
    let before = tree(&root);
    // `layouts` is extracted after `art-act1`. A flipped data byte keeps its listing
    // valid, so it fails only while extracting, after `art-act1` was merged.
    let i = good.packs.iter().position(|p| p.name == "layouts").unwrap();
    let mut broken = r3.packs[i].clone();
    broken[32] ^= 0xff;
    let mut bad = good.clone();
    with_hostile_pack(&rig, &r3, &mut bad, "layouts", "data-error", broken);

    let (result, hits) = rig.run(&rig.request(Update, &r3, &bad, Some(&m1)));
    let e = result.unwrap_err();
    assert!(e.message.contains("extraction failed"), "{e:?}");
    assert_eq!(hits[0], pack(&r3, "art-act1").0);
    assert_eq!(hits.len(), 2);
    assert_eq!(tree(&root), before, "nothing applied");
    assert_eq!(rig.installed_release().as_deref(), Some(PACK_1));

    let (result, hits) = rig.run(&rig.request(Update, &r3, &good, Some(&m1)));
    result.unwrap();
    assert_eq!(hits, packs_of(&r3, &["layouts"]).0, "art-act1 is reused");
    assert_eq!(tree(&root), overlay(release_tree(&r3), &player));
    assert_no_scratch(&root);
}

#[test]
fn the_pack_cache_keeps_only_what_the_current_plan_reuses_and_uninstall_removes_it() {
    let rig = Rig::new();
    let (r1, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    let cache = cache(&root);
    fs::create_dir_all(cache.join("unpack/stale")).unwrap();
    fs::write(cache.join("0000-stale.7z"), b"an earlier attempt").unwrap();
    rig.server.once(&pack(&r2, "layouts").0, Reply::Status(500));

    let (result, _) = rig.run(&rig.request(Update, &r2, &m2, Some(&m1)));

    assert!(result.is_err());
    let left: Vec<String> = fs::read_dir(&cache)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| !n.ends_with(".partial"))
        .collect();
    assert_eq!(left, Vec::<String>::new(), "stale entries pruned");

    fs::write(cache.join("0000-stale.7z"), b"an earlier attempt").unwrap();
    let (result, hits) = rig.run(&rig.request(Uninstall, &r1, &m1, Some(&m1)));
    result.unwrap();
    assert!(hits.is_empty());
    assert!(!cache.exists(), "uninstall removes the cache");
}

/// #298: a link at a planned pack's name inside a real cache is refused, not read.
#[test]
fn a_junction_at_a_cached_pack_name_is_refused_and_never_read_through() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    let before = tree(&root);
    let layouts = &m2
        .packs
        .iter()
        .find(|p| p.name == "layouts")
        .unwrap()
        .archive;
    fs::create_dir_all(cache(&root)).unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("keep.txt"), b"not the launcher's").unwrap();
    junction(
        &cache(&root).join(format!("{}.7z", layouts.sha256)),
        outside.path(),
    );

    let (result, hits) = rig.run(&rig.request(Update, &r2, &m2, Some(&m1)));

    assert_eq!(
        result.unwrap_err().code,
        ErrorCode::ProductRootNotDisposable
    );
    assert!(hits.is_empty());
    assert_eq!(tree(&root), before);
    assert_eq!(
        fs::read(outside.path().join("keep.txt")).unwrap(),
        b"not the launcher's"
    );
}

#[test]
fn a_pack_cache_that_is_a_junction_is_refused_and_never_written_through() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    let before = tree(&root);
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("keep.txt"), b"not the launcher's").unwrap();
    junction(&cache(&root), outside.path());

    let (result, hits) = rig.run(&rig.request(Update, &r2, &m2, Some(&m1)));

    assert_eq!(
        result.unwrap_err().code,
        ErrorCode::ProductRootNotDisposable
    );
    assert!(hits.is_empty());
    assert_eq!(tree(&root), before);
    let names: Vec<_> = fs::read_dir(outside.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["keep.txt"]);
}

/// #298: staging, backup and archive beside the product root get the pack cache's
/// link check: a junction, or a file where a folder belongs, is refused first.
#[test]
fn a_junction_or_file_at_staging_backup_or_archive_is_refused_and_never_written_through() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    let before = tree(&root);
    let sibling = |s: &str| PathBuf::from(format!("{}.resurrected-{s}", root.display()));
    let update = rig.request(Update, &r2, &m2, Some(&m1));
    for name in [
        "staging",
        "backup",
        "clean-install-backup",
        "archive",
        "download.partial",
    ] {
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("keep.txt"), b"not the launcher's").unwrap();
        junction(&sibling(name), outside.path());

        let (result, hits) = rig.run(&update);

        let e = result.unwrap_err();
        assert_eq!(e.code, ErrorCode::ProductRootNotDisposable, "{name}: {e:?}");
        assert!(hits.is_empty(), "{name}");
        assert_eq!(tree(&root), before, "{name}");
        let names: Vec<_> = fs::read_dir(outside.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["keep.txt"], "{name}");
        fs::remove_dir(sibling(name)).unwrap();
    }
    fs::write(sibling("staging"), b"a file").unwrap();
    let (result, hits) = rig.run(&update);
    assert_eq!(
        result.unwrap_err().code,
        ErrorCode::ProductRootNotDisposable
    );
    assert!(hits.is_empty());
    assert_eq!(fs::read(sibling("staging")).unwrap(), b"a file");
    fs::remove_file(sibling("staging")).unwrap();

    rig.run(&update).0.unwrap();
    assert_eq!(rig.installed_release().as_deref(), Some(PACK_2));
}

/// #298: inspection hashes the live root without holding State, so Play and page
/// reads are not held up by an update inspection that is still running. The first
/// file read blocks until the test has probed State, so no timing is involved.
#[test]
fn an_update_inspection_does_not_hold_state_while_it_hashes_the_product_folder() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let update = rig.request(Update, &r2, &m2, Some(&m1));
    forget_record(&rig, &rig.root(&r2));
    let (reading, read) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();
    let (reading, wait) = (Mutex::new(reading), Mutex::new(wait));
    let first = AtomicBool::new(true);
    let hook: Arc<dyn Fn(&Path) + Send + Sync> = Arc::new(move |_: &Path| {
        if first.swap(false, Ordering::SeqCst) {
            reading.lock().unwrap().send(()).unwrap();
            wait.lock().unwrap().recv().unwrap();
        }
    });

    std::thread::scope(|s| {
        let inspecting = s.spawn(|| {
            download::on_hash_in_this_thread(Some(hook));
            let result = ops::inspect(&rig.env(&NoFaults), &update);
            download::on_hash_in_this_thread(None);
            result
        });
        read.recv().unwrap();
        let free = rig.state.try_lock().is_ok();
        go.send(()).unwrap();
        assert!(free, "State is free while the folder is hashed");
        inspecting.join().unwrap().unwrap();
    });
}

/// Runs `f` and counts the files it reads, on this thread and the hashing
/// threads it starts.
fn reads<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let n = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&n);
    download::on_hash_in_this_thread(Some(Arc::new(move |_: &Path| {
        counter.fetch_add(1, Ordering::SeqCst);
    })));
    let out = f();
    download::on_hash_in_this_thread(None);
    (out, n.load(Ordering::SeqCst))
}

fn record_path(rig: &Rig, root: &Path) -> PathBuf {
    rig.state.lock().unwrap().file_record_path(root)
}

/// As an install by an older launcher, or by hand: no installed-file record.
fn forget_record(rig: &Rig, root: &Path) {
    fs::remove_file(record_path(rig, root)).unwrap();
}

/// The plan as the player confirms it: everything but the record's install time.
fn plan_of(i: &Inspection) -> String {
    let p = &i.plan;
    let moves = (&p.to_backup, &p.to_live, &p.to_keep, &p.carry_forward);
    let rest = (&p.prune_if_empty, p.space, &i.preserved, i.kept, &i.packs);
    format!("{moves:?} {rest:?} {:?}", i.conflicts)
}

/// #300: an untouched install plans an update from the record, reading no file,
/// and the plan is the one a full hash makes.
#[test]
fn an_unchanged_install_plans_an_update_without_reading_a_file() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    let update = rig.request(Update, &r2, &m2, Some(&m1));
    let inspect = || ops::inspect(&rig.env(&NoFaults), &update).unwrap();

    let (fast, read) = reads(inspect);
    assert_eq!(read, 0, "the install's record vouches for every file");
    forget_record(&rig, &root);
    let (full, read) = reads(inspect);
    assert_eq!(
        read,
        m1.inventory.files().len(),
        "no record: every file once"
    );
    assert_eq!(plan_of(&fast), plan_of(&full));
    assert_eq!(fast.plan.to_live.len(), 1, "only the edited layout");
    assert_eq!(reads(inspect).1, 0, "the full hash wrote the record");
    let preview = ops::inspect_from_record(&rig.env(&NoFaults), &update);
    assert_eq!(plan_of(&preview.unwrap().unwrap()), plan_of(&full));

    let (report, _) = rig.run(&update);
    report.unwrap();
    let (r3, m3) = rig.packs(PACK_3);
    let next = rig.request(Update, &r3, &m3, Some(&m2));
    let (_, read) = reads(|| ops::inspect(&rig.env(&NoFaults), &next).unwrap());
    assert_eq!(read, 0, "the update's commit wrote a fresh record");
}

/// #300: a pre-click figure never starts a hash: with no record it is `None`.
#[test]
fn the_update_figure_without_a_record_reads_nothing_and_has_no_figure() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    let update = rig.request(Update, &r2, &m2, Some(&m1));
    forget_record(&rig, &root);
    let (preview, read) = reads(|| ops::inspect_from_record(&rig.env(&NoFaults), &update));
    assert!(preview.unwrap().is_none());
    assert_eq!(read, 0);
    assert!(!record_path(&rig, &root).exists(), "and writes nothing");
    fs::write(record_path(&rig, &root), b"\x00corrupt").unwrap();
    let preview = ops::inspect_from_record(&rig.env(&NoFaults), &update);
    assert!(preview.unwrap().is_none());
    let (_, read) = reads(|| ops::inspect(&rig.env(&NoFaults), &update).unwrap());
    assert_eq!(
        read,
        m1.inventory.files().len(),
        "a corrupt record is no record"
    );
    let (preview, read) = reads(|| ops::inspect_from_record(&rig.env(&NoFaults), &update));
    assert!(preview.unwrap().is_some());
    assert_eq!(read, 0);
}

/// #300: changes the record cannot vouch for (size or time differ) are read and
/// handled by the ownership rules as before.
#[test]
fn files_changed_in_size_or_time_are_reread_and_handled_as_before() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    let player = player_files(&root, true);
    fs::write(root.join(ART_ACT1), b"damaged managed file").unwrap();
    fs::remove_file(root.join(ART_ACT2)).unwrap();
    let update = rig.request(Update, &r2, &m2, Some(&m1));

    let (insp, read) = reads(|| ops::inspect(&rig.env(&NoFaults), &update).unwrap());
    assert_eq!(read, 2, "the damaged file and the edited filter");
    let live: Vec<_> = insp.plan.to_live.iter().map(|p| p.as_str()).collect();
    for p in [ART_ACT1, ART_ACT2, LAYOUT_ACT1] {
        assert!(live.contains(&p), "{p} is restored or updated: {live:?}");
    }
    assert_eq!(insp.preserved.len(), 1, "the edited loot filter stays");
    rig.run(&update).0.unwrap();
    assert_eq!(tree(&root), overlay(release_tree(&r2), &player));
}

/// #300, as Steam: a change that keeps a file's size and modified time is not
/// noticed by an update plan; Repair, which reads everything, finds and fixes it.
#[test]
fn a_same_size_same_time_edit_is_missed_by_update_and_fixed_by_repair() {
    let rig = Rig::new();
    let (r1, m1) = rig.install(PACK_1);
    let root = rig.root(&r1);
    let path = root.join(ART_ACT1);
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    let mut bytes = fs::read(&path).unwrap();
    bytes[0] ^= 0xff;
    fs::write(&path, &bytes).unwrap();
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(time).unwrap();
    drop(file);
    let (r2, m2) = rig.packs(PACK_2);
    let update = rig.request(Update, &r2, &m2, Some(&m1));
    let insp = ops::inspect(&rig.env(&NoFaults), &update).unwrap();
    assert!(!insp.plan.to_live.iter().any(|p| p.as_str() == ART_ACT1));

    let repair = rig.request(Repair, &r1, &m1, Some(&m1));
    let (insp, read) = reads(|| ops::inspect(&rig.env(&NoFaults), &repair).unwrap());
    assert_eq!(read, m1.inventory.files().len(), "Repair reads every file");
    assert!(insp.plan.to_live.iter().any(|p| p.as_str() == ART_ACT1));
    rig.run(&repair).0.unwrap();
    assert_eq!(tree(&root), release_tree(&r1));
    let (insp, read) = reads(|| ops::inspect(&rig.env(&NoFaults), &update).unwrap());
    assert_eq!(read, 0, "Repair refreshed the record");
    assert!(!insp.plan.to_live.iter().any(|p| p.as_str() == ART_ACT1));
}

/// Edits a kept file just before live verification, so the operation fails there
/// and rolls back in process (not a crash).
struct EditBeforeLiveVerified(PathBuf);

impl FaultInjector for EditBeforeLiveVerified {
    fn check(&self, b: Boundary, p: FaultPoint) -> Result<(), InjectedFault> {
        if (b, p) == (Boundary::LiveVerified, FaultPoint::BeforeStep) {
            fs::write(&self.0, b"edited while the update ran").unwrap();
        }
        Ok(())
    }
}

/// #300: a failed activation, rolled back in process or by crash recovery, leaves
/// no record to trust; the next plan reads every file and is right.
#[test]
fn rollback_and_crash_recovery_leave_no_stale_record() {
    for crash in [true, false] {
        let rig = Rig::new();
        let (_, m1) = rig.install(PACK_1);
        let (r2, m2) = rig.packs(PACK_2);
        let root = rig.root(&r2);
        let update = rig.request(Update, &r2, &m2, Some(&m1));
        let mut before = tree(&root);
        if crash {
            let fault = FailAt {
                boundary: Boundary::StagedMovedToLive,
                point: FaultPoint::AfterEntry(0),
            };
            let record = fs::read(record_path(&rig, &root)).unwrap();
            assert!(rig.run_with(&fault, &update).0.is_err());
            // Even a record that outlived the crash is dropped by recovery.
            fs::write(record_path(&rig, &root), record).unwrap();
            let recovered = ops::recover(&rig.env(&NoFaults), rig.game.d2r(), &m2).unwrap();
            assert_eq!(recovered, Recovery::RolledBack);
        } else {
            let edit = EditBeforeLiveVerified(root.join(LAYOUT_ACT2));
            let e = rig.run_with(&edit, &update).0.unwrap_err();
            assert_eq!(e.code, ErrorCode::InventoryMismatch);
            before = with_file(before, LAYOUT_ACT2, b"edited while the update ran");
        }
        assert_eq!(tree(&root), before, "crash {crash}");
        assert!(!record_path(&rig, &root).exists(), "crash {crash}");
        let (insp, read) = reads(|| ops::inspect(&rig.env(&NoFaults), &update).unwrap());
        assert_eq!(read, m1.inventory.files().len(), "crash {crash}");
        let live = if crash { 1 } else { 2 };
        assert_eq!(insp.plan.to_live.len(), live, "crash {crash}");
        rig.run(&update).0.unwrap();
        assert_eq!(tree(&root), release_tree(&r2), "crash {crash}");
    }
}

/// #300: a cancelled download changes no file, so the record still vouches.
#[test]
fn a_cancelled_download_keeps_the_record() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let update = rig.request(Update, &r2, &m2, Some(&m1));
    let fault = FailAt {
        boundary: Boundary::DownloadComplete,
        point: FaultPoint::BeforeStep,
    };
    assert!(rig.run_with(&fault, &update).0.is_err());
    assert_eq!(
        reads(|| ops::inspect(&rig.env(&NoFaults), &update).unwrap()).1,
        0
    );
}

/// #300: uninstall drops the record, so a later install there starts afresh.
#[test]
fn uninstall_drops_the_record() {
    let rig = Rig::new();
    let (r1, m1) = rig.install(PACK_1);
    let root = rig.root(&r1);
    assert!(record_path(&rig, &root).exists());
    rig.run(&rig.request(Uninstall, &r1, &m1, Some(&m1)))
        .0
        .unwrap();
    assert!(!record_path(&rig, &root).exists());
}

/// #300 review: an inspection that can write no record (a manual install, before
/// Adopt) takes no operation lock while it hashes, so the player's Adopt click works.
#[test]
fn adopt_runs_while_its_own_inspection_hashes_a_manual_install() {
    let rig = Rig::new();
    let (r1, m1) = rig.legacy(PD2R_1);
    let root = rig.game.installed(&r1);
    let mut lock = root.clone().into_os_string();
    lock.push(".resurrected-lock");
    fs::write(lock, b"").unwrap();
    let adopt = rig.request(Adopt, &r1, &m1, None);
    let (reading, read) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();
    let (reading, wait) = (Mutex::new(reading), Mutex::new(wait));
    let first = AtomicBool::new(true);
    let hook: Arc<dyn Fn(&Path) + Send + Sync> = Arc::new(move |_: &Path| {
        if first.swap(false, Ordering::SeqCst) {
            reading.lock().unwrap().send(()).unwrap();
            wait.lock().unwrap().recv().unwrap();
        }
    });
    std::thread::scope(|s| {
        let inspecting = s.spawn(|| {
            download::on_hash_in_this_thread(Some(hook));
            let result = ops::inspect(&rig.env(&NoFaults), &adopt);
            download::on_hash_in_this_thread(None);
            result
        });
        read.recv().unwrap();
        let ran = rig.run(&adopt).0;
        go.send(()).unwrap();
        assert!(ran.is_ok(), "{ran:?}");
        inspecting.join().unwrap().unwrap();
    });
    assert_eq!(rig.installed_release().as_deref(), Some(PD2R_1));
}

/// #300 review: a player file hard-linked from outside the root and grown through
/// the other name keeps a stale size in its directory entry on NTFS; the plan
/// reads the real size, so the update succeeds.
#[test]
fn a_hard_linked_player_file_grown_elsewhere_does_not_fail_the_update() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    let outside = tempfile::tempdir_in(rig.game.d2r()).unwrap();
    let shared = outside.path().join("shared-plugin.txt");
    fs::write(&shared, b"abc").unwrap();
    fs::hard_link(&shared, root.join("shared-plugin.txt")).unwrap();
    use std::io::Write as _;
    let mut f = fs::OpenOptions::new().append(true).open(&shared).unwrap();
    f.write_all(b" grown through the other name").unwrap();
    drop(f);
    let update = rig.request(Update, &r2, &m2, Some(&m1));
    rig.run(&update).0.unwrap();
    assert_eq!(
        fs::read(root.join("shared-plugin.txt")).unwrap(),
        b"abc grown through the other name"
    );
}

fn set_mtime(path: &Path, t: std::time::SystemTime) {
    let f = fs::File::options().write(true).open(path).unwrap();
    f.set_modified(t).unwrap();
}

/// #300: the racy-time rule end to end. A file touched just now is reread and
/// not recorded; once its time is older than the window, one inspection rereads
/// it and refreshes the record, and the next reads nothing.
#[test]
fn a_touched_file_is_reread_until_it_settles_then_recorded() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    let update = rig.request(Update, &r2, &m2, Some(&m1));
    download::record_fresh_files_in_this_thread(false);
    let touched = [LAYOUT_ACT1, ART_ACT1].map(|rel| root.join(rel));
    let now = std::time::SystemTime::now();
    for p in &touched {
        set_mtime(p, now);
    }
    let inspect = || reads(|| ops::inspect(&rig.env(&NoFaults), &update).unwrap()).1;
    assert_eq!(inspect(), 2, "touched files are reread");
    assert_eq!(inspect(), 2, "and not recorded while they are fresh");
    for p in &touched {
        set_mtime(p, now - std::time::Duration::from_secs(10));
    }
    assert_eq!(inspect(), 2, "settled: reread once, and recorded");
    assert_eq!(inspect(), 0);
    let (insp, read) = reads(|| ops::inspect_from_record(&rig.env(&NoFaults), &update).unwrap());
    assert_eq!((read, insp.unwrap().plan.to_live.len()), (0, 1));
}

/// #300: a pre-click figure for an install with one edited file hashes just
/// that file, and records it, so the next figure reads nothing.
#[test]
fn the_update_figure_hashes_only_files_changed_since_the_record() {
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    edit_loot_filter(&rig.root(&r2));
    let update = rig.request(Update, &r2, &m2, Some(&m1));
    let figure = || reads(|| ops::inspect_from_record(&rig.env(&NoFaults), &update).unwrap());
    let (insp, read) = figure();
    assert!(insp.is_some());
    assert_eq!(read, 1);
    assert_eq!(figure().1, 0);
}

/// #300: recovery that cannot drop the record still reports its outcome, and the
/// record it left describes the restored files: the next plan is the full-hash plan.
#[cfg(windows)]
#[test]
fn recovery_that_cannot_drop_the_record_succeeds_and_the_record_stays_correct() {
    use std::os::windows::fs::OpenOptionsExt;
    let rig = Rig::new();
    let (_, m1) = rig.install(PACK_1);
    let (r2, m2) = rig.packs(PACK_2);
    let root = rig.root(&r2);
    let update = rig.request(Update, &r2, &m2, Some(&m1));
    let record = fs::read(record_path(&rig, &root)).unwrap();
    let fault = FailAt {
        boundary: Boundary::StagedMovedToLive,
        point: FaultPoint::AfterEntry(0),
    };
    assert!(rig.run_with(&fault, &update).0.is_err());
    fs::write(record_path(&rig, &root), record).unwrap();
    // Opened with no sharing, so the delete fails.
    let held = fs::File::options()
        .read(true)
        .share_mode(0)
        .open(record_path(&rig, &root))
        .unwrap();
    let recovered = ops::recover(&rig.env(&NoFaults), rig.game.d2r(), &m2).unwrap();
    assert_eq!(recovered, Recovery::RolledBack);
    drop(held);
    assert!(record_path(&rig, &root).exists());
    let quick = ops::inspect(&rig.env(&NoFaults), &update).unwrap();
    forget_record(&rig, &root);
    let full = ops::inspect(&rig.env(&NoFaults), &update).unwrap();
    assert_eq!(plan_of(&quick), plan_of(&full));
    rig.run(&update).0.unwrap();
    assert_eq!(tree(&root), release_tree(&r2));
}
