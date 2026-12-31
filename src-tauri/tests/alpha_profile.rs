//! Alpha League profile on a disposable installation (#326): the ordinary install
//! transaction installs Standard and then the Alpha release, the same PD2R build as
//! staged by PD2R's `tools/alpha_stage.py`, into one launcher state. Alpha lands in
//! `mods/PD2RLeague` under its own product, Standard's files and installed record stay
//! as they were, and the production preflight passes every check up to the loader
//! identity, which it checks last: the fixture carries no official loader file.

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

use resurrected_launcher_lib::alpha::{check_release, preflight, Refusal, ALPHA_MODINFO};
use resurrected_launcher_lib::contract::{NoFaults, OperationKind, ProductId, Readiness};
use resurrected_launcher_lib::install::download::Downloader;
use resurrected_launcher_lib::install::ops::{self, Env};
use resurrected_launcher_lib::install::plan::Request;
use resurrected_launcher_lib::install::preflight::SystemHost;
use resurrected_launcher_lib::state::StateStore;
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
fn alpha_installs_beside_untouched_standard_and_passes_preflight_up_to_the_loader() {
    let game = DisposableGame::new();
    let d2r = game.d2r();
    let standard = release(PD2R_REAL_LAYOUT);
    let league = release(PD2R_LEAGUE_1);
    check_release(&league.manifest, &standard.manifest).unwrap();

    let server = FixtureServer::start();
    let state_dir = tempfile::tempdir().unwrap();
    let state = Mutex::new(StateStore::open(state_dir.path()));
    let downloader = Downloader::with_tls(server.tls_config());
    let seven_zip = seven_zip();
    let cancel = AtomicBool::new(false);
    let env = Env {
        downloader: &downloader,
        seven_zip: &seven_zip,
        state: &state,
        host: &SystemHost,
        injector: &NoFaults,
        cancel: &cancel,
    };
    let install = |r: &FixtureRelease| {
        let mut manifest = r.manifest.clone();
        manifest.archive = server.serve(r);
        game.product_root(r);
        ops::run(
            &env,
            &Request {
                kind: OperationKind::Install,
                d2r,
                release: &manifest,
                release_sha256: sha256(&r.manifest_json),
                installed: None,
                earlier: &[],
                consent_clean_install: false,
            },
        )
        .unwrap();
        manifest
    };
    let standard_manifest = install(&standard);
    let standard_root = d2r.join("mods").join("PD2Resurrected");
    // ADR 0004: Standard keeps the player's own plugin.
    add_unknown_plugin(&standard_root);
    let standard_before = tree(&standard_root);
    let record = |id: &str| {
        state
            .lock()
            .unwrap()
            .installed_release(&ProductId(id.into()))
            .cloned()
    };
    let standard_record = record("pd2r").expect("Standard is installed");

    let manifest = install(&league);
    let alpha_record = record("pd2r-alpha").expect("Alpha has its own record");
    assert_eq!(alpha_record.release_id, league.manifest.release_id);
    assert_ne!(alpha_record.release_id, standard_record.release_id);
    assert_eq!(
        record("pd2r"),
        Some(standard_record.clone()),
        "Standard's record kept"
    );
    assert_eq!(tree(&standard_root), standard_before, "Standard untouched");
    // The staged layout of PD2R #3475: both modinfo files name the Alpha profile.
    let alpha_root = d2r.join("mods").join("PD2RLeague");
    for rel in ["modinfo.json", "PD2RLeague.mpq/modinfo.json"] {
        assert_eq!(
            fs::read(alpha_root.join(rel)).unwrap(),
            ALPHA_MODINFO,
            "{rel}"
        );
    }

    fs::write(d2r.join("D2RLoader.exe"), b"fixture loader exe").unwrap();
    fs::write(d2r.join("D2RCore.dll"), b"fixture loader core").unwrap();
    let config = d2r.join("d2rloader").join("config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("d2rloader.toml"),
        "[d2rloader]\ndefault_mod = \"PD2Resurrected\"\n",
    )
    .unwrap();
    let run = || {
        preflight(
            d2r,
            &manifest,
            &standard_manifest,
            &Readiness::Ready,
            &state,
        )
    };
    // Every check before the loader identity passed on the installed files.
    let refusal = run().unwrap_err();
    assert!(
        matches!(&refusal, Refusal::LoaderUnsupported(m) if m.contains("untrusted")),
        "{refusal:?}"
    );

    // Edited game data refuses Alpha before the loader is looked at.
    let data = alpha_root.join("PD2RLeague.mpq/data/global/excel/armor.txt");
    let original = fs::read(&data).unwrap();
    let mut edited = original.clone();
    edited[0] ^= 1;
    fs::write(&data, &edited).unwrap();
    assert_eq!(
        run(),
        Err(Refusal::MissingFile(
            "PD2RLeague.mpq/data/global/excel/armor.txt".into()
        ))
    );
    fs::write(&data, &original).unwrap();
    assert!(matches!(run(), Err(Refusal::LoaderUnsupported(_))));

    // A global plugin loads with every mod, so it refuses Alpha, not Standard, even
    // with the loader's switch off.
    fs::write(
        config.join("d2rloader.toml"),
        "[d2rloader.advanced]\nallow_global_extensions = false\n",
    )
    .unwrap();
    let global = d2r.join("d2rloader").join("plugins");
    fs::create_dir_all(&global).unwrap();
    fs::write(global.join("overlay.dll"), b"x").unwrap();
    assert_eq!(
        run(),
        Err(Refusal::GlobalExtensions(vec![
            "d2rloader/plugins/overlay.dll".into()
        ]))
    );
    assert_eq!(tree(&standard_root), standard_before, "Standard untouched");
    assert_eq!(
        record("pd2r"),
        Some(standard_record),
        "Standard's record kept"
    );
}
