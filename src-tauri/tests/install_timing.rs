//! Opt-in phase timings of a real, large release (#307): installs it from
//! pre-downloaded files into a disposable D2R folder, then repairs it, printing
//! how long each boundary took and how many progress counts it reported.
//!
//! `LAUNCHER_TIMING_RELEASE` names a folder holding `release-manifest.json` and
//! every pack it lists, named as in their URLs. They are hard-linked into the
//! pack cache, so the download step measures cached verification only.
//! `LAUNCHER_TIMING_MODE=archive` installs from the complete archive instead of
//! the packs, downloading it from its URL. Run with `--release -- --ignored --nocapture`.

mod support;

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;
use std::time::Instant;

use resurrected_launcher_lib::catalog::{Archive, ReleaseManifest};
use resurrected_launcher_lib::contract::{
    Boundary, FaultInjector, FaultPoint, InjectedFault, OperationKind, WriteGuard,
    DISPOSABLE_SENTINEL,
};
use resurrected_launcher_lib::install::download::Downloader;
use resurrected_launcher_lib::install::ops::{self, Env};
use resurrected_launcher_lib::install::paths::TransactionPaths;
use resurrected_launcher_lib::install::plan::{product_root, Request};
use resurrected_launcher_lib::install::preflight::SystemHost;
use resurrected_launcher_lib::state::StateStore;

#[derive(Default)]
struct Timings {
    started: Mutex<Option<(Boundary, Instant)>>,
    /// Boundary, seconds, progress counts reported during it.
    rows: Mutex<Vec<(Boundary, f64, u64)>>,
    counts: Mutex<u64>,
}

impl FaultInjector for Timings {
    fn check(&self, b: Boundary, p: FaultPoint) -> Result<(), InjectedFault> {
        match p {
            FaultPoint::BeforeStep => {
                *self.started.lock().unwrap() = Some((b, Instant::now()));
                *self.counts.lock().unwrap() = 0;
            }
            FaultPoint::AfterStep => {
                if let Some((s, at)) = self.started.lock().unwrap().take() {
                    let n = *self.counts.lock().unwrap();
                    self.rows
                        .lock()
                        .unwrap()
                        .push((s, at.elapsed().as_secs_f64(), n));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn bytes(&self, _: u64, _: u64) {
        *self.counts.lock().unwrap() += 1;
    }

    fn files(&self, _: u64, _: u64) {
        *self.counts.lock().unwrap() += 1;
    }
}

fn link(release: &Path, archive: &Archive, to: &Path) {
    let name = archive.url.rsplit('/').next().unwrap();
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::hard_link(release.join(name), to).unwrap();
}

#[test]
#[ignore = "needs LAUNCHER_TIMING_RELEASE: a downloaded real release"]
fn time_a_real_release() {
    let dir = std::env::var("LAUNCHER_TIMING_RELEASE").expect("LAUNCHER_TIMING_RELEASE");
    let release = Path::new(&dir);
    let bytes = std::fs::read(release.join("release-manifest.json")).unwrap();
    let mut manifest = ReleaseManifest::parse(&bytes).unwrap();
    if std::env::var("LAUNCHER_TIMING_MODE").as_deref() == Ok("archive") {
        manifest.packs.clear();
    }
    // Beside the release files, so hard links work.
    let game = tempfile::tempdir_in(release.parent().unwrap()).unwrap();
    let d2r = game.path().join("Diablo II Resurrected");
    let root = product_root(&d2r, &manifest);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(DISPOSABLE_SENTINEL), b"").unwrap();
    let tx = TransactionPaths::of(&WriteGuard::check(&root).unwrap());
    // A transaction never reuses a complete archive, so that one is downloaded.
    for p in &manifest.packs {
        link(release, &p.archive, &tx.pack(&p.archive));
    }

    let state_dir = tempfile::tempdir().unwrap();
    let state = Mutex::new(StateStore::open(state_dir.path()));
    let (downloader, seven_zip) = (Downloader::new(), support::seven_zip());
    let cancel = AtomicBool::new(false);
    for kind in [OperationKind::Install, OperationKind::Repair] {
        let timings = Timings::default();
        let env = Env {
            downloader: &downloader,
            seven_zip: &seven_zip,
            state: &state,
            host: &SystemHost,
            injector: &timings,
            cancel: &cancel,
        };
        let installed = (kind == OperationKind::Repair).then_some(&manifest);
        let req = Request {
            kind,
            d2r: &d2r,
            release: &manifest,
            release_sha256: support::sha256(&bytes),
            installed,
            earlier: &[],
            history: &[],
            acknowledge_save_breaking: false,
            consent_clean_install: false,
        };
        let at = Instant::now();
        ops::inspect(&env, &req).unwrap();
        let inspected = at.elapsed().as_secs_f64();
        let at = Instant::now();
        ops::run(&env, &req).unwrap();
        println!(
            "\n{kind:?}: inspect {inspected:.1}s, run {:.1}s",
            at.elapsed().as_secs_f64()
        );
        for (b, secs, counts) in timings.rows.lock().unwrap().iter() {
            println!("  {b:?}: {secs:.1}s, {counts} progress counts");
        }
    }
}
