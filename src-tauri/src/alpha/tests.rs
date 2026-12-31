//! Alpha profile tests on disposable fixture installations (#326).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::contract::Sha256Digest;
use crate::state::InstalledRelease;

use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};

use super::*;

/// The managed mod configuration a PD2R build ships (companion `loader_settings`).
const MOD_CONFIG: &str = "[d2rcore.stash]\nadd_shared_tabs = 19\n\n[d2rloader.advanced]\n\
                          entity_pool_mb = 2040\nsuppress_global_extensions = true\n";
const SAFE_GLOBAL: &str =
    "[d2rloader]\ndefault_mod = \"PD2Resurrected\"\nlaunch_arguments = \"-w\"\n";
const EXE: &[u8] = b"fixture loader exe";
const CORE: &[u8] = b"fixture loader core";

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The fixture loader build: [`EXE`] and [`CORE`] as 1.4.0-beta.
pub(crate) fn trusted() -> TrustedLoader {
    let pin = |file, bytes: &[u8]| LoaderFile {
        file,
        size: bytes.len() as u64,
        sha256: Box::leak(hex(bytes).into_boxed_str()),
    };
    TrustedLoader {
        version: ALPHA_LOADER.version,
        files: [pin("D2RLoader.exe", EXE), pin("D2RCore.dll", CORE)],
    }
}

fn fixture() -> Json {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures/catalog/valid/release-manifest.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let path = at(root, rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

type Files = Vec<(&'static str, Vec<u8>, &'static str)>;

/// A manifest for `folder` listing `files` (path, bytes, ownership), pinning the
/// fixture loader build; `edit` changes the JSON before it is parsed.
fn manifest_with(
    folder: &str,
    saves: &str,
    files: &Files,
    edit: impl FnOnce(&mut Json),
) -> ReleaseManifest {
    let mut m = fixture();
    let product = if folder == ALPHA_FOLDER {
        ALPHA_PRODUCT
    } else {
        STANDARD_PRODUCT
    };
    m["product_id"] = json!(product);
    m["release_id"] = json!(format!("{product}-0.4.0-alpha.1"));
    m["install_root"] = json!(format!("mods/{folder}"));
    m["files"] = files
        .iter()
        .map(|(p, b, o)| json!({"path": p, "size": b.len(), "sha256": hex(b), "ownership": o}))
        .collect();
    m["empty_dirs"] = json!([]);
    m["archive"]["file_count"] = json!(files.len());
    m["archive"]["total_size"] = json!(files.iter().map(|f| f.1.len()).sum::<usize>());
    let t = trusted();
    m["compatibility"]["loader_versions"] = json!([t.version]);
    m["compatibility"]["loader_builds"] = t
        .files
        .iter()
        .map(|f| json!({"version": t.version, "file": f.file, "size": f.size, "sha256": f.sha256}))
        .collect();
    m["compatibility"]["required_settings"] = json!([]);
    m["saves"]["folder"] = json!(saves);
    m["saves"]["loader_save_format"] = Json::Null;
    edit(&mut m);
    ReleaseManifest::parse(&serde_json::to_vec(&m).unwrap()).unwrap()
}

/// The bytes of [`playable`]'s Alpha manifest naming a staged `.7z` archive of
/// `size` bytes and SHA-256 `sha256` (#338).
pub(crate) fn staged_manifest(size: u64, sha256: &str) -> Vec<u8> {
    staged_manifest_of(ALPHA_FOLDER, size, sha256)
}

/// [`staged_manifest`] of `folder`: Alpha's, or [`playable`]'s Standard as a
/// private staged release (#340).
pub(crate) fn staged_manifest_of(folder: &str, size: u64, sha256: &str) -> Vec<u8> {
    let files = if folder == ALPHA_FOLDER {
        alpha_files(MOD_CONFIG)
    } else {
        standard_files(MOD_CONFIG)
    };
    let mut bytes = None;
    manifest_with(folder, folder, &files, |m| {
        pin_build(m);
        m["archive"]["format"] = json!("7z");
        m["archive"]["size"] = json!(size);
        m["archive"]["sha256"] = json!(sha256);
        bytes = Some(serde_json::to_vec(m).unwrap());
    });
    bytes.unwrap()
}

fn pin_build(m: &mut Json) {
    m["compatibility"]["game_builds"][0]["build"] = json!("3.4.95032");
    m["compatibility"]["game_builds"][0]["pe_timestamp"] = json!(0x6ad8_1202u32);
}

fn manifest(folder: &str, saves: &str, files: &Files) -> ReleaseManifest {
    manifest_with(folder, saves, files, |_| {})
}

/// Alpha as PD2R's staging writes it: [`standard_files`] with both modinfo files
/// rewritten and `d2rloader.toml` managed.
fn alpha_files(mod_config: &str) -> Files {
    vec![
        ("modinfo.json", ALPHA_MODINFO.into(), "managed"),
        (
            "PD2RLeague.mpq/modinfo.json",
            ALPHA_MODINFO.into(),
            "managed",
        ),
        (
            "PD2RLeague.mpq/data/global/excel/armor.txt",
            b"armor".into(),
            "managed",
        ),
        (
            "d2rloader/plugins/pd2r-core.dll",
            b"core plugin".into(),
            "managed",
        ),
        ("d2rloader/patches/fix.json", b"{}".into(), "managed"),
        (
            "d2rloader/config/d2rloader.toml",
            mod_config.into(),
            "managed",
        ),
    ]
}

const STANDARD_MODINFO: &[u8] =
    b"{\r\n  \"name\": \"PD2Resurrected\",\r\n  \"savepath\": \"PD2Resurrected/\"\r\n}\r\n";

/// The same PD2R build as [`alpha_files`], as Standard ships it.
fn standard_files(mod_config: &str) -> Files {
    vec![
        ("modinfo.json", STANDARD_MODINFO.into(), "managed"),
        (
            "PD2Resurrected.mpq/modinfo.json",
            STANDARD_MODINFO.into(),
            "managed",
        ),
        (
            "PD2Resurrected.mpq/data/global/excel/armor.txt",
            b"armor".into(),
            "managed",
        ),
        (
            "d2rloader/plugins/pd2r-core.dll",
            b"core plugin".into(),
            "managed",
        ),
        ("d2rloader/patches/fix.json", b"{}".into(), "managed"),
        (
            "d2rloader/config/d2rloader.toml",
            mod_config.into(),
            "shipped_default",
        ),
    ]
}

/// A disposable D2R root with the fixture loader, a safe global configuration, Alpha
/// and an untouched Standard holding a player plugin.
pub(crate) struct Install {
    pub(crate) _dir: tempfile::TempDir,
    pub(crate) _state_dir: tempfile::TempDir,
    pub(crate) root: PathBuf,
    pub(crate) alpha: ReleaseManifest,
    pub(crate) standard: ReleaseManifest,
    pub(crate) state: Mutex<StateStore>,
}

/// The verified installed-release record of `m` in `root`.
fn record_of(m: &ReleaseManifest, root: &Path) -> InstalledRelease {
    InstalledRelease {
        product_id: m.product_id.clone(),
        release_id: m.release_id.clone(),
        display_version: m.display_version.clone(),
        manifest_sha256: Sha256Digest::from_bytes([7; 32]).unwrap(),
        installed_at: 0,
        verified: true,
        packed_archive: None,
        d2r_location: Some(root.to_path_buf()),
    }
}

fn install_with(mod_config: &str) -> Install {
    install_from(alpha_files(mod_config), standard_files(mod_config))
}

fn install_from(files: Files, std_files: Files) -> Install {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    for (rel, bytes, _) in &files {
        write(&root, &format!("mods/{ALPHA_FOLDER}/{rel}"), bytes);
    }
    for (rel, bytes, _) in &std_files {
        write(&root, &format!("mods/{STANDARD_FOLDER}/{rel}"), bytes);
    }
    // ADR 0004: a player plugin in Standard's own folder stays allowed there.
    write(
        &root,
        "mods/PD2Resurrected/d2rloader/plugins/player.dll",
        b"optional",
    );
    write(&root, "D2RLoader.exe", EXE);
    write(&root, "D2RCore.dll", CORE);
    write(&root, CONFIG, SAFE_GLOBAL.as_bytes());
    let alpha = manifest(ALPHA_FOLDER, ALPHA_FOLDER, &files);
    let standard = manifest(STANDARD_FOLDER, STANDARD_FOLDER, &std_files);
    let state_dir = tempfile::tempdir().unwrap();
    let mut state = StateStore::open(state_dir.path());
    state.mark_installed(record_of(&alpha, &root)).unwrap();
    state.mark_installed(record_of(&standard, &root)).unwrap();
    Install {
        alpha,
        standard,
        state: Mutex::new(state),
        _dir: dir,
        _state_dir: state_dir,
        root,
    }
}

fn install() -> Install {
    install_with(MOD_CONFIG)
}

/// [`install`] as the app can play it (#330): both releases list D2R 3.4.95032
/// with its stamp, and `D2R.exe` carries that stamp.
pub(crate) fn playable() -> Install {
    let mut i = install();
    let pin = pin_build;
    i.alpha = manifest_with(ALPHA_FOLDER, ALPHA_FOLDER, &alpha_files(MOD_CONFIG), pin);
    i.standard = manifest_with(
        STANDARD_FOLDER,
        STANDARD_FOLDER,
        &standard_files(MOD_CONFIG),
        pin,
    );
    write(&i.root, "D2R.exe", &pe(0x6ad8_1202));
    i
}

impl Install {
    fn preflight(&self) -> Result<AlphaProfile, Refusal> {
        self.preflight_with(&self.alpha, &Readiness::Ready)
    }
    fn preflight_with(
        &self,
        alpha: &ReleaseManifest,
        r: &Readiness,
    ) -> Result<AlphaProfile, Refusal> {
        super::preflight_with(
            &self.root,
            alpha,
            &self.standard,
            r,
            &self.state,
            &trusted(),
        )
    }
    fn config(&self, text: &str) {
        write(&self.root, CONFIG, text.as_bytes());
    }
    /// The preflight result with `text` as the global configuration.
    fn with_config(&self, text: &str) -> Result<AlphaProfile, Refusal> {
        self.config(text);
        self.preflight()
    }
}

pub(crate) fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn go(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                go(&p, out);
            } else {
                out.insert(p.clone(), fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    go(root, &mut out);
    out
}

#[test]
fn ready_alpha_launches_only_its_own_mod_folder_and_writes_nothing() {
    let i = install();
    let before = snapshot(&i.root);
    let p = i.preflight().unwrap();
    assert_eq!(p.args, ["-mod", "PD2RLeague"]);
    assert_eq!(p.save_folder, "PD2RLeague");
    assert_eq!(p.root, i.root.join("mods").join("PD2RLeague"));
    assert_eq!(snapshot(&i.root), before, "preflight is read-only");
    i.preflight_with(&i.alpha, &Readiness::UpdateAvailable)
        .unwrap();
}

#[test]
fn global_extensions_refuse_alpha_whatever_the_settings_say() {
    let i = install();
    write(&i.root, "d2rloader/plugins/overlay.DLL", b"x");
    write(&i.root, "d2rloader/patches/tweak.json", b"{}");
    let refused = Err(Refusal::GlobalExtensions(vec![
        "d2rloader/plugins/overlay.DLL".into(),
        "d2rloader/patches/tweak.json".into(),
    ]));
    assert_eq!(i.preflight(), refused);
    // Neither switch is verified on the real loader, so neither admits them; the
    // fixture mod configuration already sets suppress_global_extensions = true.
    assert_eq!(
        i.with_config("[d2rloader.advanced]\nallow_global_extensions = false\n"),
        refused
    );
    let before = snapshot(&i.root);
    let _ = i.preflight();
    assert_eq!(snapshot(&i.root), before, "global files are never touched");
}

#[test]
fn files_the_loader_never_loads_do_not_refuse_alpha() {
    let i = install();
    write(&i.root, "d2rloader/plugins/readme.txt", b"x");
    write(&i.root, "d2rloader/plugins/old/plugin.dll", b"x");
    write(&i.root, "d2rloader/patches/notes.json.bak", b"x");
    write(
        &i.root,
        "mods/PD2RLeague/d2rloader/plugins/disabled/old.dll",
        b"x",
    );
    i.preflight().unwrap();
}

#[test]
fn missing_malformed_or_ambiguous_global_config_refuses_alpha() {
    let i = install();
    let invalid = |r: Result<AlphaProfile, Refusal>| {
        assert!(matches!(r, Err(Refusal::ConfigInvalid(_))), "{r:?}")
    };
    fs::remove_file(at(&i.root, CONFIG)).unwrap();
    invalid(i.preflight());
    for text in [
        "[d2rloader\n",
        "[d2rloader.advanced]\ntrusted_mods = []\ntrusted_mods = []\n",
        "[d2rloader.advanced]\ntrusted_mods = []\nTrusted_Mods = []\n",
        "[d2rloader.developer]\nenable_console = \"true\"\n",
        "[d2rloader.developer]\nenable_console = 1\n",
        "[d2rloader.advanced]\nask_before_mod_extensions = \"no\"\n",
        "[d2rloader.advanced]\ntrusted_mods = \"PD2RLeague\"\n",
        "[d2rloader.advanced]\ntrusted_mods = [1]\n",
        "d2rloader = 1\n",
        "[d2rloader]\nlaunch_arguments = 7\n",
        "[d2rloader]\nlaunch_arguments = \"-mod PD2Resurrected\"\n",
    ] {
        invalid(i.with_config(text));
    }
    i.config(SAFE_GLOBAL);
    write(&i.root, "d2rloader.toml", b"");
    invalid(i.preflight());
}

#[test]
fn debug_tools_refuse_alpha_in_every_toml_spelling() {
    let i = install();
    let debug = |k: &str| Err(Refusal::DebugEnabled(k.into()));
    for text in [
        "[d2rloader.developer]\nenable_console = true\n",
        "[d2rloader]\ndeveloper = { enable_console = true }\n",
        "d2rloader.developer.enable_console = true\n",
        "[D2RLoader.Developer]\nEnable_Console = true\n",
    ] {
        assert_eq!(i.with_config(text), debug("enable_console"), "{text}");
    }
    for text in [
        "[d2rloader]\nlaunch_arguments = \"-w -DEBUG_MODE\"\n",
        "[d2rloader]\nlaunch_arguments = '-debug_mode'\n",
        "[d2rloader]\nlaunch_arguments = \"\"\"\n-w\n-debug_mode\n\"\"\"\n",
        "[d2rloader]\nlaunch_arguments = '''\n-w\n  -debug_mode\n'''\n",
        "[d2rloader]\nlaunch_arguments = [\"-w\", \"-debug_mode\"]\n",
    ] {
        assert_eq!(i.with_config(text), debug("launch_arguments"), "{text}");
    }
    i.with_config("[d2rloader.developer]\nenable_console = false # off\n")
        .unwrap();
}

/// The global configuration's bytes after [`untrust_alpha`] on `text`.
fn untrusted(i: &Install, text: &str) -> (Result<bool, Refusal>, String) {
    i.config(text);
    let result = untrust_alpha(&i.root);
    (result, fs::read_to_string(at(&i.root, CONFIG)).unwrap())
}

#[test]
fn untrust_alpha_removes_only_the_exact_entry_and_keeps_every_other_byte() {
    let i = install();
    let crlf = "# player notes\r\n[d2rloader.advanced]\r\n# trusted\r\ntrusted_mods = [\r\n  \
                \"PD2Resurrected\", # mine\r\n  \"PD2RLeague\",\r\n  \"Other\",\r\n]\r\n\
                entity_pool_mb = 2040\r\n";
    for (before, after) in [
        (
            "[d2rloader.advanced]\ntrusted_mods = [\"PD2Resurrected\", \"pd2rleague\"]\n",
            "[d2rloader.advanced]\ntrusted_mods = [\"PD2Resurrected\"]\n",
        ),
        (
            "[d2rloader.advanced]\ntrusted_mods = ['PD2RLeague']\n",
            "[d2rloader.advanced]\ntrusted_mods = []\n",
        ),
        (
            "[d2rloader.advanced]\ntrusted_mods = [ \"PD2RLeague\" , \"Other\" ] # x\n",
            "[d2rloader.advanced]\ntrusted_mods = [ \"Other\" ] # x\n",
        ),
        (
            crlf,
            "# player notes\r\n[d2rloader.advanced]\r\n# trusted\r\ntrusted_mods = [\r\n  \
             \"PD2Resurrected\", # mine\r\n  \"Other\",\r\n]\r\nentity_pool_mb = 2040\r\n",
        ),
        (
            "[d2rloader]\nadvanced = { trusted_mods = [\"PD2RLeague\", \"Other\"] }\n",
            "[d2rloader]\nadvanced = { trusted_mods = [\"Other\"] }\n",
        ),
        (
            "d2rloader.advanced.trusted_mods = [\"Other\", \"PD2RLeague\", \"PD2RLEAGUE\"]\n",
            "d2rloader.advanced.trusted_mods = [\"Other\"]\n",
        ),
        (
            "\u{feff}[d2rloader.advanced]\ntrusted_mods = [\n  \"PD2RLeague\"\n]\n",
            "\u{feff}[d2rloader.advanced]\ntrusted_mods = [\n]\n",
        ),
    ] {
        assert_eq!(
            untrusted(&i, before),
            (Ok(true), after.to_owned()),
            "{before}"
        );
        i.preflight().unwrap();
        // Nothing left to remove: no write.
        assert_eq!(untrust_alpha(&i.root), Ok(false));
        assert_eq!(
            fs::read_dir(at(&i.root, "d2rloader/config"))
                .unwrap()
                .count(),
            1
        );
    }
}

#[test]
fn untrust_alpha_writes_nothing_without_an_exact_entry_or_on_refusal() {
    let i = install();
    for text in [
        SAFE_GLOBAL,
        "[d2rloader.advanced]\ntrusted_mods = [\"PD2Resurrected\"]\n",
        "[d2rloader.advanced]\ntrusted_mods = [\"PD2RLeague. \"]\n",
        "[d2rloader.advanced]\ntrusted_mods = [\"*\"]\n",
    ] {
        assert_eq!(untrusted(&i, text), (Ok(false), text.to_owned()), "{text}");
    }
    let unchecked = Err(Refusal::ModExtensionsUnchecked("trusted_mods".into()));
    for (text, refusal) in [
        (
            "[d2rloader.advanced]\ntrusted_mods = [\"PD2RLeague\", \"*\"]\n",
            unchecked.clone(),
        ),
        (
            "[d2rloader.advanced]\ntrusted_mods = [\"PD2RLeague\", \"PD2RLeague. \"]\n",
            unchecked,
        ),
        (
            "[d2rloader.developer]\nenable_console = true\n\
             [d2rloader.advanced]\ntrusted_mods = [\"PD2RLeague\"]\n",
            Err(Refusal::DebugEnabled("enable_console".into())),
        ),
        (
            "[d2rloader.advanced]\ntrusted_mods = [\"PD2RLeague\"]\nTrusted_Mods = []\n",
            Err(Refusal::ConfigInvalid(
                "d2rloader.advanced.trusted_mods is set twice".into(),
            )),
        ),
    ] {
        assert_eq!(untrusted(&i, text), (refusal, text.to_owned()), "{text}");
    }
    let sibling = at(&i.root, "d2rloader/config/d2rloader.toml.pd2r-launcher.tmp");
    fs::write(&sibling, b"unrelated").unwrap();
    // A change since the read is never overwritten.
    let text = "[d2rloader.advanced]\ntrusted_mods = [\"PD2RLeague\"]\n";
    i.config(text);
    assert!(matches!(
        replace_config(&at(&i.root, CONFIG), b"earlier", b"later"),
        Err(Refusal::ConfigInvalid(_))
    ));
    assert_eq!(fs::read_to_string(at(&i.root, CONFIG)).unwrap(), text);
    assert_eq!(fs::read(&sibling).unwrap(), b"unrelated");
    assert_eq!(fs::read_dir(sibling.parent().unwrap()).unwrap().count(), 2);
    // Strict preflight still refuses the entry; only Play's own preflight lets it by.
    assert_eq!(
        i.preflight(),
        Err(Refusal::ModExtensionsUnchecked("trusted_mods".into()))
    );
    super::play_preflight(
        &i.root,
        &i.alpha,
        &i.standard,
        &Readiness::Ready,
        &i.state,
        &trusted(),
    )
    .unwrap();
}

/// A configuration folder reached through a junction is never written.
#[cfg(windows)]
#[test]
fn untrust_alpha_refuses_a_linked_config_folder() {
    let i = install();
    let text = "[d2rloader.advanced]\ntrusted_mods = [\"PD2RLeague\"]\n";
    i.config(text);
    let real = i.root.join("elsewhere");
    fs::rename(at(&i.root, "d2rloader/config"), &real).unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(at(&i.root, "d2rloader/config"))
        .arg(&real)
        .output()
        .is_ok_and(|o| o.status.success());
    if !made {
        eprintln!("SKIPPED: mklink /J failed");
        return;
    }
    assert!(matches!(
        untrust_alpha(&i.root),
        Err(Refusal::ConfigInvalid(_))
    ));
    assert_eq!(
        fs::read_to_string(real.join("d2rloader.toml")).unwrap(),
        text
    );
}

#[test]
fn unchecked_mod_extensions_refuse_alpha_in_every_toml_spelling() {
    let i = install();
    let unchecked = |k: &str| Err(Refusal::ModExtensionsUnchecked(k.into()));
    for text in [
        "[d2rloader.advanced]\ntrusted_mods = [\"PD2Resurrected\", \"pd2rleague\"]\n",
        "[d2rloader.advanced]\ntrusted_mods = ['PD2RLeague']\n",
        "[d2rloader.advanced]\ntrusted_mods = [\n  \"PD2Resurrected\",\n  \"PD2RLeague\",\n]\n",
        "[d2rloader]\nadvanced = { trusted_mods = [\"PD2RLeague\"] }\n",
        "[d2rloader.advanced]\ntrusted_mods = [\"PD2RLeague. \"]\n",
        "[d2rloader.advanced]\ntrusted_mods = [\"*\"]\n",
    ] {
        assert_eq!(i.with_config(text), unchecked("trusted_mods"), "{text}");
    }
    for key in ["allow_mod_extensions", "ask_before_mod_extensions"] {
        let text = format!("[d2rloader.advanced]\n{key} = false\n");
        assert_eq!(i.with_config(&text), unchecked(key));
    }
    // Trusting Standard is Standard's business.
    i.with_config("[d2rloader.advanced]\ntrusted_mods = [\n  'PD2Resurrected',\n]\n")
        .unwrap();
}

#[test]
fn only_the_trusted_loader_build_runs_alpha() {
    let i = install();
    let unsupported = |r: Result<AlphaProfile, Refusal>| {
        assert!(matches!(r, Err(Refusal::LoaderUnsupported(_))), "{r:?}")
    };
    let files = alpha_files(MOD_CONFIG);
    let alpha = |edit: fn(&mut Json)| manifest_with(ALPHA_FOLDER, ALPHA_FOLDER, &files, edit);

    // Broad series trust, an extra version, an unpinned or a wrongly pinned loader.
    unsupported(i.preflight_with(
        &alpha(|m| {
            let c = m["compatibility"].as_object_mut().unwrap();
            c.remove("loader_versions");
            c.remove("loader_builds");
            c.insert("loader_series".into(), json!(["1.4"]));
        }),
        &Readiness::Ready,
    ));
    unsupported(i.preflight_with(
        &alpha(|m| {
            let c = &mut m["compatibility"];
            c["loader_versions"] = json!(["1.4.0-beta", "1.4.1"]);
            let mut later = c["loader_builds"][0].clone();
            later["version"] = json!("1.4.1");
            c["loader_builds"].as_array_mut().unwrap().push(later);
        }),
        &Readiness::Ready,
    ));
    unsupported(i.preflight_with(
        &alpha(|m| m["compatibility"]["loader_builds"] = json!([])),
        &Readiness::Ready,
    ));
    unsupported(i.preflight_with(
        &alpha(|m| m["compatibility"]["loader_builds"][1]["size"] = json!(1)),
        &Readiness::Ready,
    ));
    // The release's pins of the fixture build are not the official 1.4.0-beta files.
    unsupported(preflight(
        &i.root,
        &i.alpha,
        &i.standard,
        &Readiness::Ready,
        &i.state,
    ));

    // Installed bytes that are not the trusted build, whatever their version says.
    write(&i.root, "D2RCore.dll", b"fixture loader cor3");
    unsupported(i.preflight());
    fs::remove_file(at(&i.root, "D2RCore.dll")).unwrap();
    unsupported(i.preflight());
    write(&i.root, "D2RCore.dll", CORE);
    write(&i.root, "D2RLoader.exe", b"patched");
    unsupported(i.preflight());
}

#[test]
fn alpha_needs_the_existing_readiness_boundary() {
    let i = install();
    for r in [
        Readiness::D2rMissing,
        Readiness::LoaderMissing,
        Readiness::LoaderModified {
            file: "D2RLoader.exe".into(),
            version: "1.4.0-beta".into(),
            update_fixes: false,
        },
        Readiness::NotInstalled,
        Readiness::RepairNeeded,
    ] {
        let got = i.preflight_with(&i.alpha, &r);
        assert!(matches!(got, Err(Refusal::NotReady(_))), "{r:?}: {got:?}");
    }
}

#[test]
fn mod_config_is_managed_verified_and_limited_to_safe_keys() {
    let i = install();
    write(
        &i.root,
        "mods/PD2RLeague/d2rloader/config/d2rloader.toml",
        b"[d2rcore.stash]\n",
    );
    assert_eq!(i.preflight(), Err(Refusal::MissingFile(CONFIG.into())));

    for (text, key) in [
        (
            "[d2rloader.developer]\nenable_console = true\n",
            "d2rloader.developer",
        ),
        (
            "[d2rloader]\nlaunch_arguments = \"-w\"\n",
            "d2rloader.launch_arguments",
        ),
        (
            "[d2rloader.advanced]\ntrusted_mods = []\n",
            "d2rloader.advanced.trusted_mods",
        ),
        (
            "[d2rloader.advanced]\nTrusted_Mods = ['PD2RLeague']\n",
            "d2rloader.advanced.Trusted_Mods",
        ),
        (
            "[d2rloader.advanced]\nask_before_mod_extensions = true\n",
            "d2rloader.advanced.ask_before_mod_extensions",
        ),
        (
            "[d2rloader.advanced]\nentity_pool_mb = \"2040\"\n",
            "d2rloader.advanced.entity_pool_mb",
        ),
        (
            "[d2rloader.advanced]\nsuppress_global_extensions = 1\n",
            "d2rloader.advanced.suppress_global_extensions",
        ),
        ("default_mod = \"PD2RLeague\"\n", "default_mod"),
        ("d2rcore = 1\n", "d2rcore"),
        ("[d2rcore\n", "not valid TOML"),
    ] {
        let i = install_with(text);
        assert_eq!(
            i.preflight(),
            Err(Refusal::ModConfigUnsafe(key.into())),
            "{text}"
        );
    }

    let not_alpha =
        |r: Result<(), Refusal>| assert!(matches!(r, Err(Refusal::NotAlphaRelease(_))), "{r:?}");
    let mut editable = alpha_files(MOD_CONFIG);
    editable[5].2 = "shipped_default";
    not_alpha(check_release(
        &manifest(ALPHA_FOLDER, ALPHA_FOLDER, &editable),
        &i.standard,
    ));
    let without = alpha_files(MOD_CONFIG)[..5].to_vec();
    not_alpha(check_release(
        &manifest(ALPHA_FOLDER, ALPHA_FOLDER, &without),
        &i.standard,
    ));
}

#[test]
fn alpha_must_be_the_same_pd2r_build_as_standard() {
    let i = install();
    let other =
        |r: Result<(), Refusal>| assert!(matches!(r, Err(Refusal::NotSameBuild(_))), "{r:?}");
    let files = alpha_files(MOD_CONFIG);
    let alpha = |files: &Files| manifest(ALPHA_FOLDER, ALPHA_FOLDER, files);

    other(check_release(
        &manifest_with(ALPHA_FOLDER, ALPHA_FOLDER, &files, |m| {
            m["display_version"] = json!("0.4.1")
        }),
        &i.standard,
    ));
    other(check_release(
        &manifest_with(ALPHA_FOLDER, ALPHA_FOLDER, &files, |m| {
            m["compatibility"]["game_builds"][0]["build"] = json!("other")
        }),
        &i.standard,
    ));
    let mut changed = files.clone();
    changed[3].1 = b"league-only plugin".to_vec();
    other(check_release(&alpha(&changed), &i.standard));
    // d2rloader.toml keeps Standard's bytes; only its ownership differs.
    let mut config = files.clone();
    config[5].1 = format!("{MOD_CONFIG}\n").into_bytes();
    other(check_release(&alpha(&config), &i.standard));
    let mut extra = files.clone();
    extra.push((
        "PD2RLeague.mpq/data/global/excel/runes.txt",
        b"x".to_vec(),
        "managed",
    ));
    other(check_release(&alpha(&extra), &i.standard));
    let missing: Files = files
        .iter()
        .filter(|f| f.0 != "d2rloader/patches/fix.json")
        .cloned()
        .collect();
    other(check_release(&alpha(&missing), &i.standard));
    // The preflight runs the same check.
    assert!(matches!(
        i.preflight_with(&alpha(&changed), &Readiness::Ready),
        Err(Refusal::NotSameBuild(_))
    ));
}

#[test]
fn only_release_plugins_and_patches_load_with_alpha() {
    let i = install();
    write(
        &i.root,
        "mods/PD2RLeague/d2rloader/plugins/player.dll",
        b"x",
    );
    assert_eq!(
        i.preflight(),
        Err(Refusal::UnapprovedFile(
            "d2rloader/plugins/player.dll".into()
        ))
    );

    let i = install();
    write(
        &i.root,
        "mods/PD2RLeague/d2rloader/plugins/pd2r-core.dll",
        b"tampered!!!",
    );
    assert_eq!(
        i.preflight(),
        Err(Refusal::MissingFile(
            "d2rloader/plugins/pd2r-core.dll".into()
        ))
    );

    let i = install();
    fs::remove_file(at(&i.root, "mods/PD2RLeague/d2rloader/patches/fix.json")).unwrap();
    assert_eq!(
        i.preflight(),
        Err(Refusal::MissingFile("d2rloader/patches/fix.json".into()))
    );
}

#[test]
fn unlisted_data_files_refuse_alpha() {
    let i = install();
    write(
        &i.root,
        "mods/PD2RLeague/PD2RLeague.mpq/data/global/excel/runes.txt",
        b"x",
    );
    assert_eq!(
        i.preflight(),
        Err(Refusal::UnapprovedFile(
            "PD2RLeague.mpq/data/global/excel/runes.txt".into()
        ))
    );
}

#[test]
fn both_modinfo_files_must_be_the_alpha_league_modinfo() {
    assert!(names_alpha(ALPHA_MODINFO));
    assert!(!names_alpha(STANDARD_MODINFO));
    assert_eq!(hex(ALPHA_MODINFO), ALPHA_MODINFO_SHA256);
    let not_alpha =
        |r: Result<(), Refusal>| assert!(matches!(r, Err(Refusal::NotAlphaRelease(_))), "{r:?}");
    let i = install();
    for (n, bytes) in [
        // The bytes 8f0c4338's fixture kept at the root, and a one-line rewrite.
        (0, STANDARD_MODINFO.to_vec()),
        (1, STANDARD_MODINFO.to_vec()),
        (
            0,
            br#"{"name": "PD2RLeague", "savepath": "PD2RLeague/"}"#.to_vec(),
        ),
        (
            1,
            br#"{"name": "PD2RLeague", "savepath": "PD2Resurrected/"}"#.to_vec(),
        ),
    ] {
        let mut files = alpha_files(MOD_CONFIG);
        files[n].1 = bytes;
        not_alpha(check_release(
            &manifest(ALPHA_FOLDER, ALPHA_FOLDER, &files),
            &i.standard,
        ));
    }
    for rel in ["modinfo.json", "PD2RLeague.mpq/modinfo.json"] {
        let i = install();
        write(
            &i.root,
            &format!("mods/PD2RLeague/{rel}"),
            br#"{"savepath": "PD2Resurrected/"}"#,
        );
        assert_eq!(i.preflight(), Err(Refusal::MissingFile(rel.into())));
    }
}

#[test]
fn edited_game_data_refuses_alpha() {
    let i = install();
    // Same size, so only the bytes give it away.
    let rel = "PD2RLeague.mpq/data/global/excel/armor.txt";
    write(&i.root, &format!("mods/PD2RLeague/{rel}"), b"ARMOR");
    assert_eq!(i.preflight(), Err(Refusal::MissingFile(rel.into())));
    write(&i.root, &format!("mods/PD2RLeague/{rel}"), b"armor");
    i.preflight().unwrap();
}

#[test]
fn alpha_needs_its_own_verified_installed_record() {
    let i = install();
    let refused = |i: &Install| {
        let r = i.preflight();
        assert!(matches!(r, Err(Refusal::NotReady(_))), "{r:?}");
    };
    let mut other = record_of(&i.alpha, &i.root);
    other.release_id = "pd2r-alpha-0.3.0".into();
    i.state.lock().unwrap().mark_installed(other).unwrap();
    refused(&i);
    i.state
        .lock()
        .unwrap()
        .mark_unverified(&i.alpha.product_id)
        .unwrap();
    refused(&i);
    i.state
        .lock()
        .unwrap()
        .remove_installed(&i.alpha.product_id)
        .unwrap();
    refused(&i);
    // Standard's record is not Alpha's.
    assert!(i
        .state
        .lock()
        .unwrap()
        .installed_release(&i.standard.product_id)
        .is_some());
}

#[test]
fn release_must_be_an_isolated_alpha_release() {
    let files = alpha_files(MOD_CONFIG);
    let i = install();
    let not_alpha =
        |r: Result<(), Refusal>| assert!(matches!(r, Err(Refusal::NotAlphaRelease(_))), "{r:?}");

    not_alpha(check_release(
        &manifest(STANDARD_FOLDER, ALPHA_FOLDER, &files),
        &i.standard,
    ));
    not_alpha(check_release(
        &manifest(ALPHA_FOLDER, STANDARD_FOLDER, &files),
        &i.standard,
    ));
    let standard_in_alpha_saves =
        manifest(STANDARD_FOLDER, "pd2rleague", &standard_files(MOD_CONFIG));
    not_alpha(check_release(&i.alpha, &standard_in_alpha_saves));

    let mut editable = files.clone();
    editable[3].2 = "shipped_default";
    not_alpha(check_release(
        &manifest(ALPHA_FOLDER, ALPHA_FOLDER, &editable),
        &i.standard,
    ));
    for n in [0, 1] {
        let mut modinfo_editable = files.clone();
        modinfo_editable[n].2 = "shipped_default";
        not_alpha(check_release(
            &manifest(ALPHA_FOLDER, ALPHA_FOLDER, &modinfo_editable),
            &i.standard,
        ));
        let mut without = files.clone();
        without.remove(n);
        not_alpha(check_release(
            &manifest(ALPHA_FOLDER, ALPHA_FOLDER, &without),
            &i.standard,
        ));
    }
    // Distinct products and release ids, so the two installed records never collide.
    for edit in [
        (|m: &mut Json| m["product_id"] = json!("pd2r")) as fn(&mut Json),
        |m| m["release_id"] = json!("pd2r-0.4.0-alpha.1"),
    ] {
        not_alpha(check_release(
            &manifest_with(ALPHA_FOLDER, ALPHA_FOLDER, &files, edit),
            &i.standard,
        ));
    }
    let as_alpha = manifest_with(
        STANDARD_FOLDER,
        STANDARD_FOLDER,
        &standard_files(MOD_CONFIG),
        |m| m["product_id"] = json!(ALPHA_PRODUCT),
    );
    not_alpha(check_release(&i.alpha, &as_alpha));

    check_release(&i.alpha, &i.standard).unwrap();
}

/// The real published Standard release and the Alpha manifest PD2R's staging writes
/// from it (PD2R #3475). Neither is in Git: point `PD2R_STANDARD_MANIFEST` and
/// `PD2R_ALPHA_MANIFEST` at local copies and run with `--ignored`.
#[test]
#[ignore = "needs a real release manifest pair on disk"]
fn real_release_manifest_pair_passes_check_release() {
    let read = |var: &str| {
        let path = std::env::var(var).unwrap_or_else(|_| panic!("set {var}"));
        ReleaseManifest::parse(&fs::read(path).unwrap()).unwrap()
    };
    let (standard, alpha) = (read("PD2R_STANDARD_MANIFEST"), read("PD2R_ALPHA_MANIFEST"));
    check_release(&alpha, &standard).unwrap();
    // Before #326's fix the root modinfo.json was compared with Standard's.
    assert_ne!(
        find(&alpha, "modinfo.json").unwrap().sha256,
        find(&standard, "modinfo.json").unwrap().sha256
    );
}

/// A minimal PE header with `stamp` as its TimeDateStamp.
fn pe(stamp: u32) -> Vec<u8> {
    let mut b = vec![0u8; 0x60];
    b[..2].copy_from_slice(b"MZ");
    b[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
    b[0x40..0x44].copy_from_slice(b"PE\0\0");
    b[0x48..0x4c].copy_from_slice(&stamp.to_le_bytes());
    b
}

#[test]
fn alpha_needs_the_on_disk_3_4_95032_stamp_even_without_a_manifest_pin() {
    let dir = tempfile::tempdir().unwrap();
    let with_build = |build: &str| {
        manifest_with(ALPHA_FOLDER, ALPHA_FOLDER, &alpha_files(MOD_CONFIG), |m| {
            m["compatibility"]["game_builds"][0]["build"] = json!(build);
            m["compatibility"]["game_builds"][0]
                .as_object_mut()
                .unwrap()
                .remove("pe_timestamp");
        })
    };
    let alpha = with_build("3.4.95032");
    assert!(alpha.compatibility.game_builds[0].pe_timestamp.is_none());
    // No D2R.exe, another build's stamp, the in-memory image stamp: refused.
    assert!(matches!(
        check_game_build(dir.path(), &alpha),
        Err(Refusal::GameBuildUnsupported(_))
    ));
    for stamp in [0x6a00_0000, 0x6ad8_1203] {
        write(dir.path(), "D2R.exe", &pe(stamp));
        assert!(check_game_build(dir.path(), &alpha).is_err());
    }
    write(dir.path(), "D2R.exe", &pe(0x6ad8_1202));
    assert_eq!(check_game_build(dir.path(), &alpha), Ok(()));
    // A release that does not list the build refuses even with the right stamp.
    assert!(check_game_build(dir.path(), &with_build("3.3.93847")).is_err());
}

/// The release's [`MOD_CONFIG`] as D2RLoader 1.4.0-beta rewrites it at startup:
/// commented defaults under each table and new tables holding only comments.
fn loader_rewrite(config: &str, nl: &str) -> String {
    let mut out = String::new();
    for line in config.lines() {
        out += line;
        out += nl;
        if line.starts_with('[') {
            out += &format!("# A setting the loader documents.{nl}# some_default = true{nl}{nl}");
        }
    }
    out + &format!(
        "{nl}[d2rcore.automap]{nl}# show_area_name = true{nl}{nl}[d2rloader.plugins]{nl}\
         # load_order = [\"a\", \"*\"]{nl}"
    )
}

#[test]
fn loader_generated_comments_and_empty_tables_keep_alpha_playable() {
    for nl in ["\n", "\r\n"] {
        // PD2R's release configuration has no comments or blank lines of its own.
        let release = MOD_CONFIG.replace("\n\n", "\n").replace('\n', nl);
        let i = install_with(&release);
        let mod_config = format!("mods/{ALPHA_FOLDER}/{CONFIG}");
        let generated = loader_rewrite(&release, nl);
        write(&i.root, &mod_config, generated.as_bytes());
        let before = snapshot(&i.root);
        i.preflight().unwrap();
        assert_eq!(snapshot(&i.root), before, "the rewrite is left as it is");
        // More documented defaults from a later loader start change no setting either.
        let more = generated.replace("# some_default", &format!("# Another.{nl}# other"));
        write(&i.root, &mod_config, more.as_bytes());
        i.preflight().unwrap();
        // A release configuration with comments of its own fails closed after a rewrite.
        let i = install_with(&format!("# PD2R{nl}{release}"));
        write(&i.root, &mod_config, generated.as_bytes());
        assert_eq!(i.preflight(), Err(Refusal::MissingFile(CONFIG.into())));
    }
}

#[test]
fn settings_hidden_in_a_loader_rewrite_still_refuse_alpha() {
    let i = install();
    let mod_config = format!("mods/{ALPHA_FOLDER}/{CONFIG}");
    let generated = loader_rewrite(MOD_CONFIG, "\n");
    for text in [
        generated.clone() + "[d2rloader.developer]\nenable_console = true\n",
        generated.clone() + "[d2rloader.plugins]\nload_order = [\"x\"]\n",
        generated.replace("add_shared_tabs = 19", "add_shared_tabs = 20"),
        generated.replace("add_shared_tabs = 19", "add_shared_tabs = 19 # edited"),
        generated.replace("entity_pool_mb = 2040\n", ""),
        generated.clone() + "[d2rcore.stash]\nadd_shared_tabs = 19\n",
        generated.replace(
            "[d2rcore.stash]\n",
            "[d2rcore.stash]\nmode = \"\"\"\n# text\n\"\"\"\n",
        ),
        [QOL_MOVED, MOD_CONFIG.as_bytes()]
            .concat()
            .iter()
            .map(|&b| b as char)
            .collect(),
    ] {
        write(&i.root, &mod_config, text.as_bytes());
        assert_eq!(
            i.preflight(),
            Err(Refusal::MissingFile(CONFIG.into())),
            "{text}"
        );
    }
}

/// Controller QOL's shared settings as a release ships them, ending in per-skill aim
/// defaults the plugin moves into the player's skill profile.
const QOL: &str = "# Shared controls.\r\n[qol]\r\ncursor_speed = 1.0\r\n\r\n[aim]\r\n\
                   lead = true # comment\r\n\r\n# Per-skill defaults, moved on first start.\r\n\
                   [aim.amazon]\r\n\"28\" = true\r\n[aim.sorceress]\r\n\"36\" = false\r\n";
/// [`QOL`] after Controller QOL's first start.
fn qol_migrated_text() -> Vec<u8> {
    let kept = &QOL[..QOL.find("\r\n\r\n# Per-skill").unwrap() + 2];
    [QOL_MOVED, kept.as_bytes()].concat()
}

/// [`install`] whose release also ships `extra` as managed files.
fn install_plus(extra: &[(&'static str, &[u8])]) -> Install {
    let add = |mut files: Files| {
        files.extend(extra.iter().map(|(p, b)| (*p, b.to_vec(), "managed")));
        files
    };
    install_from(
        add(alpha_files(MOD_CONFIG)),
        add(standard_files(MOD_CONFIG)),
    )
}

#[test]
fn controller_qol_skill_migration_keeps_alpha_playable() {
    let i = install_plus(&[(QOL_CONFIG, QOL.as_bytes())]);
    let qol = format!("mods/{ALPHA_FOLDER}/{QOL_CONFIG}");
    // The player's skill profile and other generated settings are not release files.
    write(&i.root, &format!("{qol}.1234.5678.1.bak"), QOL.as_bytes());
    write(&i.root, &qol, &qol_migrated_text());
    write(
        &i.root,
        &format!("mods/{ALPHA_FOLDER}/d2rloader/config/controller-qol-skills/a.overrides.toml"),
        b"[aim.amazon]\n\"28\" = false\n",
    );
    write(&i.root, &format!("{qol}.1.2.3.bak"), b"an older backup");
    let before = snapshot(&i.root);
    i.preflight().unwrap();
    assert_eq!(
        snapshot(&i.root),
        before,
        "player settings are left as they are"
    );
}

#[test]
fn controller_qol_rewrites_other_than_the_migration_refuse_alpha() {
    let migrated = qol_migrated_text();
    let as_text = |b: &[u8]| String::from_utf8(b.to_vec()).unwrap();
    let edited = as_text(&migrated).replace("cursor_speed = 1.0", "cursor_speed = 9.0");
    let partial = as_text(&migrated) + "[aim.amazon]\r\n\"28\" = true\r\n";
    let bak = |b: &[u8]| ("controller-qol-updates.toml.1.bak".to_owned(), b.to_vec());
    type Backup = Option<(String, Vec<u8>)>;
    let cases: Vec<(Vec<u8>, Backup)> = vec![
        // No backup, a backup with other bytes, or one under another name.
        (migrated.clone(), None),
        (migrated.clone(), Some(bak(b"[qol]\r\n"))),
        (
            migrated.clone(),
            Some(("controller-qol-updates.bak".into(), QOL.into())),
        ),
        (
            migrated.clone(),
            Some(("other.toml.1.bak".into(), QOL.into())),
        ),
        // A changed setting, or a migration that does not match the backup.
        (edited.into_bytes(), Some(bak(QOL.as_bytes()))),
        (partial.into_bytes(), Some(bak(QOL.as_bytes()))),
        (
            migrated[QOL_MOVED.len()..].to_vec(),
            Some(bak(QOL.as_bytes())),
        ),
        (
            [QOL_MOVED, QOL.as_bytes(), b"# more\r\n"].concat(),
            Some(bak(QOL.as_bytes())),
        ),
        // The loader's rewrite is not Controller QOL's.
        (
            loader_rewrite(QOL, "\r\n").into_bytes(),
            Some(bak(QOL.as_bytes())),
        ),
    ];
    for (text, backup) in cases {
        let i = install_plus(&[(QOL_CONFIG, QOL.as_bytes())]);
        let config = format!("mods/{ALPHA_FOLDER}/d2rloader/config");
        write(&i.root, &format!("mods/{ALPHA_FOLDER}/{QOL_CONFIG}"), &text);
        if let Some((name, bytes)) = &backup {
            write(&i.root, &format!("{config}/{name}"), bytes);
        }
        assert_eq!(
            i.preflight(),
            Err(Refusal::MissingFile(QOL_CONFIG.into())),
            "{} with {backup:?}",
            as_text(&text)
        );
    }
    // A release whose aim sections are not last is never taken apart.
    let mixed = QOL.replace("[aim.sorceress]", "[other]");
    let i = install_plus(&[(QOL_CONFIG, mixed.as_bytes())]);
    let qol = format!("mods/{ALPHA_FOLDER}/{QOL_CONFIG}");
    write(&i.root, &format!("{qol}.1.bak"), mixed.as_bytes());
    write(&i.root, &qol, &qol_migrated_text());
    assert_eq!(i.preflight(), Err(Refusal::MissingFile(QOL_CONFIG.into())));
}

#[test]
fn startup_rewrites_of_other_managed_files_refuse_alpha() {
    let other = "d2rloader/config/other-plugin.toml";
    let text = "[rules]\nenabled = true\n";
    for rewrite in [
        loader_rewrite(text, "\n").into_bytes(),
        [QOL_MOVED, text.as_bytes()].concat(),
    ] {
        let i = install_plus(&[(other, text.as_bytes())]);
        let path = format!("mods/{ALPHA_FOLDER}/{other}");
        write(&i.root, &format!("{path}.1.bak"), text.as_bytes());
        write(&i.root, &path, &rewrite);
        assert_eq!(i.preflight(), Err(Refusal::MissingFile(other.into())));
    }
}

#[test]
fn settings_reason_classifies_loader_settings_separately_from_install_mismatches() {
    for (refusal, want) in [
        (
            Refusal::DebugEnabled("enable_console".into()),
            Some("enable_console"),
        ),
        (
            Refusal::DebugEnabled("launch_arguments".into()),
            Some("launch_arguments_debug"),
        ),
        (Refusal::DebugEnabled("other".into()), Some("debug_enabled")),
        (
            Refusal::ModExtensionsUnchecked("allow_mod_extensions".into()),
            Some("allow_mod_extensions"),
        ),
        (
            Refusal::ModExtensionsUnchecked("ask_before_mod_extensions".into()),
            Some("ask_before_mod_extensions"),
        ),
        (
            Refusal::ModExtensionsUnchecked("trusted_mods".into()),
            Some("trusted_mods"),
        ),
        (
            Refusal::ConfigInvalid(
                "d2rloader.toml in the game folder makes the configuration ambiguous".into(),
            ),
            Some("config_ambiguous"),
        ),
        (
            Refusal::ConfigInvalid(
                "d2rloader/config/d2rloader.toml is missing; start D2RLoader once".into(),
            ),
            Some("config_missing"),
        ),
        (
            Refusal::ConfigInvalid("d2rloader/config/d2rloader.toml is not a regular file".into()),
            Some("config_not_regular"),
        ),
        (
            Refusal::ConfigInvalid(
                "d2rloader/config/d2rloader.toml changed while it was updated; try again".into(),
            ),
            Some("config_changed"),
        ),
        (
            Refusal::ConfigInvalid("d2rloader.advanced.trusted_mods is set twice".into()),
            Some("config_duplicate_key"),
        ),
        (
            Refusal::ConfigInvalid(
                "d2rloader/config/d2rloader.toml is not valid TOML: duplicate key `x`".into(),
            ),
            Some("config_duplicate_key"),
        ),
        (
            Refusal::ConfigInvalid(
                "d2rloader/config/d2rloader.toml is not valid TOML: unclosed array".into(),
            ),
            Some("config_malformed"),
        ),
        (
            Refusal::ConfigInvalid(
                "d2rloader.developer.enable_console must be true or false".into(),
            ),
            Some("config_bad_type"),
        ),
        (
            Refusal::ConfigInvalid("launch_arguments names a mod".into()),
            Some("launch_arguments_mod"),
        ),
        (
            Refusal::ConfigInvalid("launch_arguments must be text".into()),
            Some("launch_arguments_invalid"),
        ),
        (
            Refusal::ConfigInvalid("trusted_mods must be a list".into()),
            Some("trusted_mods_invalid"),
        ),
        (
            Refusal::ConfigInvalid("something unexpected".into()),
            Some("config_invalid"),
        ),
        (
            Refusal::ModConfigUnsafe("d2rloader.developer".into()),
            Some("mod_config_unsafe"),
        ),
        // Genuine install/release mismatches and other categories return None.
        (
            Refusal::MissingFile("d2rloader/patches/fix.json".into()),
            None,
        ),
        (
            Refusal::UnapprovedFile("d2rloader/plugins/x.dll".into()),
            None,
        ),
        (Refusal::NotAlphaRelease("wrong folder".into()), None),
        (Refusal::NotSameBuild("differs".into()), None),
        (Refusal::NotReady("not installed".into()), None),
        (Refusal::LoaderUnsupported("wrong build".into()), None),
        (Refusal::GameBuildUnsupported("wrong stamp".into()), None),
        (Refusal::HeldExtensions("collision".into()), None),
        (Refusal::GlobalExtensions(vec!["x.dll".into()]), None),
        (Refusal::Io("boom".into()), None),
    ] {
        assert_eq!(refusal.settings_reason(), want, "{refusal:?}");
    }
}
