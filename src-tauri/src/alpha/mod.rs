//! Alpha League profile (#326): the separate `mods/PD2RLeague` mod folder beside an
//! untouched `mods/PD2Resurrected` on the same D2R installation.
//!
//! Staging uses the ordinary install transaction with the Alpha release manifest
//! ([`check_release`] first), so it writes only under `mods/PD2RLeague` and keeps
//! every [`crate::contract::WriteGuard`] rule. [`preflight`] then checks, read-only,
//! that a launch would load only release-approved extensions with debug tools off,
//! and returns the [`AlphaProfile`] Play (#328, #329) starts. Nothing here starts a
//! process, and the loader's global configuration changes in one narrow case only:
//! [`untrust_alpha`], called by an authorized Alpha Play before publishing saves,
//! removes the exact `PD2RLeague` entry from `trusted_mods` (#347). Every check fails
//! closed: anything unread, unexpected or ambiguous refuses Alpha. Passing preflight is
//! not runtime proof of isolation (see `docs/specs/alpha-profile.md`).
//!
//! D2RLoader facts this relies on (PluginSDK README; the 1.4.0-beta binary's
//! default `d2rloader/config/d2rloader.toml`), trusted only for [`ALPHA_LOADER`]:
//! - `<game>/d2rloader/plugins/*.dll` and `<game>/d2rloader/patches/*.json` load with
//!   every mod and never prompt. Their exclusion by `allow_global_extensions = false`
//!   or a mod's `suppress_global_extensions` is not verified in a real game, so any
//!   of them refuses Alpha whatever those settings say; an authorized Alpha Play sets
//!   them aside for the game and puts them back afterwards ([`held`], #353).
//! - A mod loads only the `*.dll` files directly in `mods/<mod>/d2rloader/plugins`
//!   and the `*.json` files directly in `mods/<mod>/d2rloader/patches`. With
//!   `ask_before_mod_extensions = true` (the default) the loader checks their hashes;
//!   a mod in `trusted_mods` skips that check; `allow_mod_extensions = false` loads none.
//! - A mod's own `d2rloader.toml` overrides `[d2rcore.*]` and some
//!   `[d2rloader.advanced]` keys; Alpha ships it as a managed file and allows only the
//!   keys listed in [`check_mod_config`].
//! - Debug tools need `[d2rloader.developer] enable_console = true` or the
//!   `-debug_mode` argument.
//! - Saves go to `Saved Games\Diablo II Resurrected\mods\<savepath>` from the mod's
//!   `modinfo.json`.
//! - The global configuration's `[d2rcore.*]` keys apply to every mod where the mod's
//!   own configuration does not set them; preflight does not check them (a residual
//!   in `docs/specs/alpha-profile.md`).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

use sha2::{Digest, Sha256};
use toml::{Table, Value};

use crate::catalog::{Ownership, ReleaseManifest};
use crate::contract::{ExpectedFile, LauncherError, Readiness};
use crate::install::download::hash_file;
use crate::install::journal::real_dir;
use crate::install::preserve::{at, Files, OnDisk};
use crate::install::record;
use crate::state::StateStore;

pub use league::LEAGUE;

// The League product record's values under the names the profile checks use.
pub const ALPHA_FOLDER: &str = LEAGUE.folder;
pub const STANDARD_FOLDER: &str = LEAGUE.standard_folder;
pub const ALPHA_PRODUCT: &str = LEAGUE.product;
pub const STANDARD_PRODUCT: &str = LEAGUE.project;
pub const ALPHA_MODINFO: &[u8] = LEAGUE.modinfo;
const ALPHA_MODINFO_SHA256: &str = LEAGUE.modinfo_sha256;

/// One file of a trusted D2RLoader build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoaderFile {
    /// Relative to the D2R installation root.
    pub file: &'static str,
    pub size: u64,
    /// Lowercase hex SHA-256.
    pub sha256: &'static str,
}

/// The one D2RLoader build whose loading rules Alpha relies on, pinned by bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedLoader {
    pub version: &'static str,
    pub files: [LoaderFile; 2],
}

/// D2RLoader 1.4.0-beta, the build PD2R pins (`release.toml` `[d2rloader]`); sizes and
/// hashes of the official files from PD2R's loader 1.4.0 binary research. Any other
/// build, 1.4 patches included, refuses Alpha until its rules are checked.
pub const ALPHA_LOADER: TrustedLoader = TrustedLoader {
    version: "1.4.0-beta",
    files: [
        LoaderFile {
            file: "D2RLoader.exe",
            size: 22_834_520,
            sha256: "ebca4731f2a9e0115b50efe397b0c4028c40d1f0da9f4d75905c0350ce2d12a5",
        },
        LoaderFile {
            file: "D2RCore.dll",
            size: 23_290_712,
            sha256: "ee2ad5b74b4c2bd2bb76b7dbcf3a6c24e7bb5bad005987995655ccd8e4517d2a",
        },
    ],
};

const PLUGINS: &str = "d2rloader/plugins";
const PATCHES: &str = "d2rloader/patches";
/// The loader configuration, relative to the game root (global) or a mod root (the mod's).
const CONFIG: &str = "d2rloader/config/d2rloader.toml";

/// A verified Alpha launch: `D2RLoader.exe` with exactly `args`, from the D2R root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlphaProfile {
    /// `<d2r>/mods/PD2RLeague`.
    pub root: PathBuf,
    /// The folder under D2R's per-user mod save directory.
    pub save_folder: String,
    /// `["-mod", "PD2RLeague"]`: no debug or other argument.
    pub args: [String; 2],
}

/// Why Alpha is refused. Standard play is never affected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The release is not an Alpha League release (folder, saves, file ownership).
    NotAlphaRelease(String),
    /// The Alpha release is not the same PD2R build as the installed Standard release.
    NotSameBuild(String),
    /// Alpha's readiness (`game::readiness::assess`) does not allow Play.
    NotReady(String),
    /// The release pin or the installed loader files are not [`ALPHA_LOADER`].
    LoaderUnsupported(String),
    /// The global loader configuration is missing, unreadable, malformed or ambiguous.
    ConfigInvalid(String),
    /// The global loader configuration turns debug tools on.
    DebugEnabled(String),
    /// Global plugins or patches are present (relative paths).
    GlobalExtensions(Vec<String>),
    /// The loader would not check or not load Alpha's own extensions.
    ModExtensionsUnchecked(String),
    /// Alpha's own `d2rloader.toml` sets something other than the allowed keys.
    ModConfigUnsafe(String),
    /// A file the release does not approve would load (relative to the Alpha root).
    UnapprovedFile(String),
    /// A release file is missing or differs (relative to the Alpha root).
    MissingFile(String),
    /// `D2R.exe` is not a game build Alpha League is verified on.
    GameBuildUnsupported(String),
    /// Global plugins or patches could not be set aside for Alpha or put back
    /// (#353): a link, a name collision, a locked file or an unreadable journal.
    HeldExtensions(String),
    /// Reading the installation failed.
    Io(String),
}

impl Refusal {
    /// Stable, allowlisted reason key for D2RLoader setting or configuration
    /// refusals (#361), used by the frontend to pick safe player copy without
    /// ever displaying diagnostic messages or paths.
    pub(crate) fn settings_reason(&self) -> Option<&'static str> {
        match self {
            Refusal::DebugEnabled(key) => Some(match key.as_str() {
                "enable_console" => "enable_console",
                "launch_arguments" => "launch_arguments_debug",
                _ => "debug_enabled",
            }),
            Refusal::ModExtensionsUnchecked(key) => Some(match key.as_str() {
                "allow_mod_extensions" => "allow_mod_extensions",
                "ask_before_mod_extensions" => "ask_before_mod_extensions",
                "trusted_mods" => "trusted_mods",
                _ => "mod_extensions_unchecked",
            }),
            Refusal::ConfigInvalid(detail) => Some(config_invalid_reason(detail)),
            Refusal::ModConfigUnsafe(_) => Some("mod_config_unsafe"),
            Refusal::NotAlphaRelease(_)
            | Refusal::NotSameBuild(_)
            | Refusal::NotReady(_)
            | Refusal::LoaderUnsupported(_)
            | Refusal::GlobalExtensions(_)
            | Refusal::UnapprovedFile(_)
            | Refusal::MissingFile(_)
            | Refusal::GameBuildUnsupported(_)
            | Refusal::HeldExtensions(_)
            | Refusal::Io(_) => None,
        }
    }
}

fn config_invalid_reason(detail: &str) -> &'static str {
    if detail.contains("in the game folder") {
        "config_ambiguous"
    } else if detail.contains("is missing") {
        "config_missing"
    } else if detail.contains("is not a regular file") || detail.contains("is not a real folder") {
        "config_not_regular"
    } else if detail.contains("changed while it was updated") {
        "config_changed"
    } else if detail.contains("is set twice") || detail.contains("duplicate key") {
        "config_duplicate_key"
    } else if detail.contains("is not valid TOML") {
        "config_malformed"
    } else if detail.contains("is not a table") || detail.contains("must be true or false") {
        "config_bad_type"
    } else if detail.contains("launch_arguments names a mod") {
        "launch_arguments_mod"
    } else if detail.starts_with("launch_arguments") {
        "launch_arguments_invalid"
    } else if detail.contains("trusted_mods") {
        "trusted_mods_invalid"
    } else {
        "config_invalid"
    }
}

impl From<LauncherError> for Refusal {
    fn from(e: LauncherError) -> Self {
        Refusal::Io(e.message)
    }
}

fn io(what: &str, e: io::Error) -> Refusal {
    Refusal::Io(format!("{what}: {e}"))
}

/// The manifest paths of the mod's two `modinfo.json` files: the mod root's and its
/// data folder's.
fn modinfo_paths(m: &ReleaseManifest) -> [String; 2] {
    modinfo_paths_of(m.mod_folder())
}

fn modinfo_paths_of(folder: &str) -> [String; 2] {
    ["modinfo.json".into(), format!("{folder}.mpq/modinfo.json")]
}

/// `path` without `prefix`, compared ignoring ASCII case as Windows does.
fn strip_ci<'p>(path: &'p str, prefix: &str) -> Option<&'p str> {
    path.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &path[prefix.len()..])
}

fn under(path: &str, dir: &str) -> bool {
    strip_ci(path, &format!("{dir}/")).is_some_and(|rest| !rest.is_empty())
}

/// Checks the trusted Alpha release manifest before it is staged: it is product
/// `pd2r-alpha` beside Standard's `pd2r` with its own release id, installs to
/// `mods/PD2RLeague`, keeps saves in their own folder apart from Standard's, ships
/// both `modinfo.json` files as managed [`ALPHA_MODINFO`] and its `d2rloader.toml` as
/// a managed file, every plugin or patch it ships is managed (release-approved, never
/// player-edited), and it is the same PD2R build as the installed Standard release.
pub fn check_release(alpha: &ReleaseManifest, standard: &ReleaseManifest) -> Result<(), Refusal> {
    let refuse = |s: String| Err(Refusal::NotAlphaRelease(s));
    if alpha.product_id.0 != ALPHA_PRODUCT || standard.product_id.0 != STANDARD_PRODUCT {
        return refuse(format!(
            "products {} and {} are not {ALPHA_PRODUCT} and {STANDARD_PRODUCT}",
            alpha.product_id.0, standard.product_id.0
        ));
    }
    if alpha.release_id == standard.release_id {
        return refuse(format!("release id {} is Standard's", alpha.release_id));
    }
    if alpha.mod_folder() != ALPHA_FOLDER {
        return refuse(format!("installs to {}", alpha.install_root.as_str()));
    }
    let saves = alpha.saves.folder.as_str().trim_end_matches('/');
    let shared = |other: &str| saves.eq_ignore_ascii_case(other.trim_end_matches('/'));
    if !shared(ALPHA_FOLDER)
        || shared(standard.saves.folder.as_str())
        || standard.mod_folder().eq_ignore_ascii_case(ALPHA_FOLDER)
    {
        return refuse(format!("save folder {saves} is not Alpha's own"));
    }
    let [root_info, data_info] = modinfo_paths(alpha);
    for rel in [root_info, data_info, CONFIG.to_owned()] {
        match find(alpha, &rel) {
            None => return refuse(format!("{rel} is not a release file")),
            Some(f) if alpha.ownership_of(&f.path) != Ownership::Managed => {
                return refuse(format!("{rel} is player-editable"))
            }
            Some(f)
                if rel != CONFIG
                    && (f.size != ALPHA_MODINFO.len() as u64
                        || f.sha256.to_string() != ALPHA_MODINFO_SHA256) =>
            {
                return refuse(format!("{rel} is not the Alpha League modinfo"))
            }
            Some(_) => {}
        }
    }
    for f in extensions(alpha) {
        if alpha.ownership_of(&f.path) != Ownership::Managed {
            return refuse(format!("{} is player-editable", f.path.as_str()));
        }
    }
    check_same_build(alpha, standard)
}

/// The Alpha League release of the verified Standard release manifest `standard`
/// (its exact bytes), as PD2R's `tools/alpha_stage.py` stages it (#352): product
/// `pd2r-alpha`, release id `pd2r-alpha-<version>`, installed to `mods/PD2RLeague`
/// with saves in `PD2RLeague`, `PD2Resurrected.mpq/` as `PD2RLeague.mpq/`, both
/// `modinfo.json` files [`ALPHA_MODINFO`], `d2rloader.toml` managed and no required
/// settings. Every other byte, and every pack download, is Standard's: a schema-4
/// release's packs keep Standard's assets, so the install extracts them through
/// Standard's listing ([`crate::install::extract::extract_packs`]). Deterministic.
///
/// Returns the manifest and the bytes it parses from (whose SHA-256 identifies it);
/// the parsed packs' `content_id` and `archive` are then set back to Standard's. It
/// passes [`check_release`] against `standard`, or is refused.
pub fn derive_manifest(standard: &[u8]) -> Result<(ReleaseManifest, Vec<u8>), Refusal> {
    use serde_json::{json, Value as Json};
    let refuse = |s: String| Refusal::NotAlphaRelease(s);
    let source = ReleaseManifest::parse(standard).map_err(|e| refuse(e.to_string()))?;
    if source.product_id.0 != STANDARD_PRODUCT || source.mod_folder() != STANDARD_FOLDER {
        return Err(refuse(format!(
            "{} is not the Standard release",
            source.release_id
        )));
    }
    let mut doc: Json = serde_json::from_slice(standard).map_err(|e| refuse(e.to_string()))?;
    doc["product_id"] = json!(ALPHA_PRODUCT);
    doc["release_id"] = json!(format!("{ALPHA_PRODUCT}-{}", source.display_version));
    doc["install_root"] = json!(format!("mods/{ALPHA_FOLDER}"));
    doc["saves"]["folder"] = json!(ALPHA_FOLDER);
    doc["compatibility"]["required_settings"] = json!([]);
    let data = format!("{STANDARD_FOLDER}.mpq/");
    let modinfo = hex(&Sha256::digest(ALPHA_MODINFO));
    let mut files = Vec::new();
    for f in doc["files"].as_array_mut().into_iter().flatten() {
        let path = f["path"].as_str().unwrap_or_default();
        let path = match strip_ci(path, &data) {
            Some(rest) => format!("{ALPHA_FOLDER}.mpq/{rest}"),
            None => path.to_owned(),
        };
        if modinfo_paths(&source)
            .iter()
            .chain(&modinfo_paths_of(ALPHA_FOLDER))
            .any(|m| m.eq_ignore_ascii_case(&path))
        {
            f["size"] = json!(ALPHA_MODINFO.len());
            f["sha256"] = json!(modinfo);
        }
        if path.eq_ignore_ascii_case(CONFIG) {
            f["ownership"] = json!("managed");
            if let Some(o) = f.as_object_mut() {
                o.remove("previous_default_sha256");
            }
        }
        f["path"] = json!(path);
        let parsed = || -> Option<ExpectedFile> {
            Some(ExpectedFile {
                path: crate::contract::RelativePath::new(f["path"].as_str()?).ok()?,
                size: f["size"].as_u64()?,
                sha256: f["sha256"].as_str()?.parse().ok()?,
            })
        };
        files.push((
            f["pack"].as_u64(),
            parsed().ok_or_else(|| refuse("malformed file".into()))?,
        ));
    }
    let total = |members: &[ExpectedFile]| members.iter().map(|f| f.size).sum::<u64>();
    if let Some(packs) = doc.get_mut("packs").and_then(Json::as_array_mut) {
        // Valid identities over the renamed members, for parsing only.
        for (i, p) in packs.iter_mut().enumerate() {
            let members: Vec<_> = (files.iter())
                .filter(|(pack, _)| *pack == Some(i as u64))
                .map(|(_, f)| f.clone())
                .collect();
            // `pack_content_id` (docs/specs/release-packs.md), which catalog keeps private.
            let mut lines: Vec<_> = (members.iter())
                .map(|f| format!("{}\t{}\t{}\n", f.path.as_str(), f.size, f.sha256))
                .collect();
            lines.sort();
            let id = hex(&Sha256::digest(
                format!("d2r-pack-content-v1\n{}", lines.concat()).as_bytes(),
            ));
            let url = p["archive"]["url"].as_str().unwrap_or_default();
            let base = url.rsplit_once("/pack-").map_or(url, |(b, _)| b);
            p["archive"]["url"] = json!(format!("{base}/pack-{id}.7z"));
            p["archive"]["total_size"] = json!(total(&members));
            p["content_id"] = json!(id);
        }
        // The complete archive is Standard's, for manual installs only.
        if let Some(o) = doc.as_object_mut() {
            o.remove("archive");
        }
    } else if doc["archive"].is_object() {
        let all: Vec<_> = files.iter().map(|(_, f)| f.clone()).collect();
        doc["archive"]["total_size"] = json!(total(&all));
    }
    let bytes = serde_json::to_vec_pretty(&doc).map_err(|e| refuse(e.to_string()))?;
    let mut alpha = ReleaseManifest::parse(&bytes).map_err(|e| refuse(e.to_string()))?;
    for (a, s) in alpha.packs.iter_mut().zip(&source.packs) {
        a.content_id = s.content_id.clone();
        a.archive = s.archive.clone();
    }
    if source.packs.is_empty() {
        alpha.archive = source.archive.clone();
    }
    check_release(&alpha, &source)?;
    Ok((alpha, bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Standard's verified installation in `d2r`, to seed a fresh Alpha install of the
/// [`derive_manifest`] release with ([`crate::install::ops::run_seeded`]): matching
/// files are taken from it, and both `modinfo.json` files are [`ALPHA_MODINFO`].
/// `None` when State records no verified `standard` installation there.
pub fn seed<'a>(
    state: &Mutex<StateStore>,
    d2r: &Path,
    standard: &'a ReleaseManifest,
) -> Result<Option<crate::install::reuse::Seed<'a>>, LauncherError> {
    let fixed = modinfo_paths_of(ALPHA_FOLDER).map(|p| (p, ALPHA_MODINFO));
    crate::install::reuse::Seed::installed(state, d2r, standard, fixed.into())
}

/// The two releases carry the same PD2R build: the same version and game builds, and
/// the same files with the same bytes, apart from each one's two `modinfo.json` files
/// (Alpha's are [`ALPHA_MODINFO`]). `d2rloader.toml` has Standard's bytes; only its
/// ownership differs. Data files compare across the two `.mpq` folder names.
fn check_same_build(alpha: &ReleaseManifest, standard: &ReleaseManifest) -> Result<(), Refusal> {
    let refuse = |s: String| Err(Refusal::NotSameBuild(s));
    if alpha.display_version != standard.display_version {
        return refuse(format!(
            "version {} is not Standard's {}",
            alpha.display_version, standard.display_version
        ));
    }
    if alpha.compatibility.game_builds != standard.compatibility.game_builds {
        return refuse("game builds differ from Standard's".into());
    }
    let build = |m: &ReleaseManifest| {
        let data = format!("{}.mpq/", m.mod_folder());
        let mut files: Vec<_> = m
            .inventory
            .files()
            .iter()
            .filter_map(|f| {
                let p = f.path.as_str();
                let rel = match strip_ci(p, &data) {
                    Some(rest) => format!("<data>/{rest}"),
                    None => p.to_owned(),
                }
                .to_ascii_uppercase();
                let own = rel == "MODINFO.JSON" || rel == "<DATA>/MODINFO.JSON";
                (!own).then_some((rel, f.size, f.sha256))
            })
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        files
    };
    let (a, s) = (build(alpha), build(standard));
    // Sorted by path, which a release lists once; a real release has ~30k files.
    let has = |list: &[(String, u64, _)], f: &(String, u64, _)| {
        list.binary_search_by(|x| x.0.cmp(&f.0))
            .is_ok_and(|i| list[i] == *f)
    };
    if let Some(f) = a.iter().find(|f| !has(&s, f)) {
        return refuse(format!("{} differs from Standard", f.0));
    }
    if let Some(f) = s.iter().find(|f| !has(&a, f)) {
        return refuse(format!("{} of Standard is missing", f.0));
    }
    Ok(())
}

/// The release's plugins and patches: every file under the two extension folders.
fn extensions(m: &ReleaseManifest) -> impl Iterator<Item = &ExpectedFile> {
    m.inventory
        .files()
        .iter()
        .filter(|f| under(f.path.as_str(), PLUGINS) || under(f.path.as_str(), PATCHES))
}

/// The files the loader loads from `dir`: regular `*.<ext>` files directly in it.
/// A missing folder holds none.
fn loadable(dir: &Path, ext: &str) -> Result<Vec<String>, Refusal> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io("reading an extension folder", e)),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| io("reading an extension folder", e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_file = entry.file_type().is_ok_and(|t| !t.is_dir());
        let matches = Path::new(&name)
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case(ext));
        if is_file && matches {
            out.push(name);
        }
    }
    out.sort();
    Ok(out)
}

/// Whether `path` is a regular file of exactly `size` bytes and SHA-256 `sha256`.
fn file_is(path: &Path, size: u64, sha256: &str) -> Result<bool, Refusal> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && m.len() == size => {}
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(io("reading a pinned file", e)),
    }
    let (len, sha) = hash_file(path, &AtomicBool::new(false))?;
    let hex: String = sha.iter().map(|b| format!("{b:02x}")).collect();
    Ok(len == size && hex == sha256)
}

fn file_matches(path: &Path, f: &ExpectedFile) -> Result<bool, Refusal> {
    file_is(path, f.size, &f.sha256.to_string())
}

/// Read-only Alpha preflight on the D2R installation at `d2r`, with the installed
/// Alpha and Standard releases' manifests, Alpha's `readiness`, as
/// `game::readiness::assess` gave it for the Alpha manifest just before, and the
/// launcher's `state` (locked only to read Alpha's installed-release record).
///
/// Refuses unless all of these hold:
/// 1. [`check_release`], including the same PD2R build as Standard.
/// 2. `readiness` is `ready` or `update_available` (game build, loader version and
///    installed release verified by the existing readiness boundary), and `state`
///    records this Alpha release as installed and verified in `d2r`.
/// 3. The global loader configuration parses as TOML, unambiguously, and leaves debug
///    tools off, loads and checks mod extensions, and does not trust `PD2RLeague`.
/// 4. No global plugin or patch is present, whatever the loader's settings.
/// 5. `mods/PD2RLeague` is a real folder whose loadable plugins and patches are
///    exactly the release's, byte for byte; its `d2rloader.toml` is the release's and
///    sets only allowed keys; both its `modinfo.json` files are the release's, named
///    `PD2RLeague` with savepath `PD2RLeague`.
/// 6. Nothing the release does not list lies in its `PD2RLeague.mpq` data folder, and
///    every managed release file (game data included) has the release's bytes.
/// 7. The release pins exactly [`ALPHA_LOADER`], and the installed `D2RLoader.exe` and
///    `D2RCore.dll` have its bytes. Checked last, so a fixture install without the
///    official loader files still exercises every other check.
pub fn preflight(
    d2r: &Path,
    alpha: &ReleaseManifest,
    standard: &ReleaseManifest,
    readiness: &Readiness,
    state: &Mutex<StateStore>,
) -> Result<AlphaProfile, Refusal> {
    preflight_with(d2r, alpha, standard, readiness, state, &ALPHA_LOADER)
}

/// [`preflight`] against `trusted`; only unit tests pass another loader build.
pub(crate) fn preflight_with(
    d2r: &Path,
    alpha: &ReleaseManifest,
    standard: &ReleaseManifest,
    readiness: &Readiness,
    state: &Mutex<StateStore>,
    trusted: &TrustedLoader,
) -> Result<AlphaProfile, Refusal> {
    checked_preflight(d2r, alpha, standard, readiness, state, trusted, false)
}

/// [`preflight_with`] for an authorized Alpha Play, which then calls [`held::hold`]
/// and [`untrust_alpha`]: global plugins and patches and the exact `PD2RLeague` entry
/// in the global `trusted_mods` are let through here and nothing else is relaxed.
pub(crate) fn play_preflight(
    d2r: &Path,
    alpha: &ReleaseManifest,
    standard: &ReleaseManifest,
    readiness: &Readiness,
    state: &Mutex<StateStore>,
    trusted: &TrustedLoader,
) -> Result<AlphaProfile, Refusal> {
    checked_preflight(d2r, alpha, standard, readiness, state, trusted, true)
}

fn checked_preflight(
    d2r: &Path,
    alpha: &ReleaseManifest,
    standard: &ReleaseManifest,
    readiness: &Readiness,
    state: &Mutex<StateStore>,
    trusted: &TrustedLoader,
    play: bool,
) -> Result<AlphaProfile, Refusal> {
    check_release(alpha, standard)?;
    if !matches!(readiness, Readiness::Ready | Readiness::UpdateAvailable) {
        return Err(Refusal::NotReady(format!("{readiness:?}")));
    }
    let root = at(d2r, alpha.install_root.as_str());
    let (installed, record_path) = {
        let s = state
            .lock()
            .map_err(|_| Refusal::Io("the launcher state is unavailable".into()))?;
        let r = s.installed_release(&alpha.product_id).cloned();
        (r, s.file_record_path(&root))
    };
    let Some(installed) =
        installed.filter(|r| r.verified && r.is_at(d2r) && r.release_id == alpha.release_id)
    else {
        return Err(Refusal::NotReady(format!(
            "{} is not the verified installed Alpha release here",
            alpha.release_id
        )));
    };
    check_global_config(&global_config(d2r)?.1, play)?;
    // Play sets global extensions aside under the operation lock ([`held::hold`]),
    // which requires none left before spawning; inspection still refuses them.
    let found: Vec<_> = [(PLUGINS, "dll"), (PATCHES, "json")]
        .into_iter()
        .map(|(dir, ext)| {
            loadable(&at(d2r, dir), ext).map(|v| {
                v.into_iter()
                    .map(|n| format!("{dir}/{n}"))
                    .collect::<Vec<_>>()
            })
        })
        .collect::<Result<Vec<_>, _>>()?
        .concat();
    if !play && !found.is_empty() {
        return Err(Refusal::GlobalExtensions(found));
    }
    match fs::symlink_metadata(&root) {
        Ok(m) if real_dir(&m) => {}
        Ok(_) => {
            return Err(Refusal::NotAlphaRelease(format!(
                "{} is not a real folder",
                alpha.install_root.as_str()
            )))
        }
        Err(e) => return Err(io("reading the Alpha folder", e)),
    }
    check_extensions(&root, alpha)?;
    check_mod_config(&root, alpha)?;
    let stamps = record::load(&record_path, &root, &installed).unwrap_or_default();
    let packed = installed.packed_archive;
    if let Some(receipt) = packed {
        check_mpq(&root, alpha, receipt, stamps.clone())?;
    }
    check_modinfo(&root, alpha, packed.is_some())?;
    if packed.is_none() {
        check_data_folder(&root, alpha)?;
    }
    check_inventory(&root, alpha, stamps, packed.is_some())?;
    check_loader(d2r, alpha, trusted)?;
    Ok(AlphaProfile {
        root,
        save_folder: ALPHA_FOLDER.to_owned(),
        args: ["-mod".to_owned(), ALPHA_FOLDER.to_owned()],
    })
}

/// Every managed release file, game data included, has the release's size and
/// SHA-256, or is a startup rewrite that [`rewritten`] maps back to them. A file the
/// installed-file record (#300) vouches for by its size and modified time is not read
/// again; with no record every managed file is hashed.
///
/// Packed, the MPQ's members are vouched for by [`check_mpq`] and skipped here.
fn check_inventory(
    root: &Path,
    alpha: &ReleaseManifest,
    trusted: record::Stamps,
    packed: bool,
) -> Result<(), Refusal> {
    let data = format!("{}.mpq/", alpha.mod_folder());
    let managed: Vec<_> = (alpha.inventory.files().iter())
        .filter(|f| alpha.ownership_of(&f.path) == Ownership::Managed)
        .filter(|f| !packed || strip_ci(f.path.as_str(), &data).is_none())
        .collect();
    let paths: Vec<_> = (managed.iter())
        .map(|f| (at(root, f.path.as_str()), f.path.as_str().to_owned()))
        .collect();
    let mut files = Files::trusting(trusted);
    files.prefetch(&paths, &AtomicBool::new(false), &mut |_| {});
    for (f, (path, rel)) in managed.iter().zip(&paths) {
        if files.on_disk(path, rel)? != OnDisk::File((f.size, *f.sha256.as_bytes()))
            && rewritten(root, f)?.is_none()
        {
            return Err(Refusal::MissingFile(rel.clone()));
        }
    }
    Ok(())
}

/// The release allows exactly `trusted.version`, pins `D2RLoader.exe`, and pins only
/// `trusted`'s files; the installed loader files have `trusted`'s bytes.
fn check_loader(
    d2r: &Path,
    alpha: &ReleaseManifest,
    trusted: &TrustedLoader,
) -> Result<(), Refusal> {
    let unsupported = |s: String| Err(Refusal::LoaderUnsupported(s));
    let c = &alpha.compatibility;
    if !c.loader_series.is_empty() || c.loader_versions != [trusted.version] {
        return unsupported(format!(
            "the release must allow only loader {}",
            trusted.version
        ));
    }
    let is_trusted = |b: &crate::catalog::LoaderBuild| {
        b.version == trusted.version
            && trusted.files.iter().any(|t| {
                b.file.as_str().eq_ignore_ascii_case(t.file)
                    && b.size == t.size
                    && b.sha256.to_string() == t.sha256
            })
    };
    if let Some(b) = c.loader_builds.iter().find(|b| !is_trusted(b)) {
        return unsupported(format!("the release pins an untrusted {}", b.file.as_str()));
    }
    if !c
        .loader_builds
        .iter()
        .any(|b| b.file.as_str().eq_ignore_ascii_case(trusted.files[0].file))
    {
        return unsupported(format!(
            "the release does not pin {}",
            trusted.files[0].file
        ));
    }
    for t in &trusted.files {
        if !file_is(&at(d2r, t.file), t.size, t.sha256)? {
            return unsupported(format!("{} is not the trusted build", t.file));
        }
    }
    Ok(())
}

fn invalid<T>(s: String) -> Result<T, Refusal> {
    Err(Refusal::ConfigInvalid(s))
}

/// The global `d2rloader.toml`'s text and parsed table. Missing, unreadable, linked or
/// malformed (duplicate keys included) refuses; so does a second `d2rloader.toml` in
/// the game folder, as which file the loader reads then is not verified.
fn global_config(d2r: &Path) -> Result<(String, Table), Refusal> {
    if fs::symlink_metadata(at(d2r, "d2rloader.toml")).is_ok() {
        return invalid(
            "d2rloader.toml in the game folder makes the configuration ambiguous".into(),
        );
    }
    let path = at(d2r, CONFIG);
    match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return invalid(format!("{CONFIG} is not a regular file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return invalid(format!("{CONFIG} is missing; start D2RLoader once"))
        }
        Err(e) => return Err(io("reading the loader configuration", e)),
    }
    let text = fs::read_to_string(&path).map_err(|e| io("reading the loader configuration", e))?;
    let table = parse_config(&text)?;
    Ok((text, table))
}

fn parse_config(text: &str) -> Result<Table, Refusal> {
    text.parse::<Table>()
        .or_else(|e| invalid(format!("{CONFIG} is not valid TOML: {}", e.message())))
}

/// The strict global configuration check ([`preflight`]'s), run again by Alpha Play
/// right before it publishes the save set and starts the game.
pub(crate) fn check_global(d2r: &Path) -> Result<(), Refusal> {
    check_global_config(&global_config(d2r)?.1, false)
}

const TRUSTED_MODS: [&str; 3] = ["d2rloader", "advanced", "trusted_mods"];

/// An exact `PD2RLeague` entry, as D2RLoader's "Always allow this mod" writes it.
fn trusts_alpha(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|n| n.eq_ignore_ascii_case(ALPHA_FOLDER))
}

/// Removes every exact `PD2RLeague` entry from the global `trusted_mods` and returns
/// whether it wrote (#347): the one global loader setting Alpha changes, so D2RLoader
/// checks Alpha's plugins and patches again and Allow approves only the current set.
/// It never adds trust or relaxes another setting.
///
/// Called only by an authorized Alpha Play after [`play_preflight`], under the
/// operation lock with no game running. Writes nothing when no exact entry is listed,
/// and refuses, writing nothing, when the folders are links, the file is unsafe or
/// unparsable, any other setting would change, or the result fails [`check_global`]
/// (a wildcard, or a name differing only in trailing dots or spaces, is refused, never
/// removed). Only the entries' text, their separators and lines holding nothing else
/// are cut; every other byte (BOM, comments, line endings, other mods) is kept. The
/// file is replaced by a rename from a sibling, and only if it still has the bytes read.
pub(crate) fn untrust_alpha(d2r: &Path) -> Result<bool, Refusal> {
    for dir in ["d2rloader", "d2rloader/config"] {
        match fs::symlink_metadata(at(d2r, dir)) {
            Ok(m) if real_dir(&m) => {}
            _ => return invalid(format!("{dir} is not a real folder")),
        }
    }
    let (text, old) = global_config(d2r)?;
    match lookup(&old, &TRUSTED_MODS)? {
        Some(Value::Array(names)) if names.iter().any(trusts_alpha) => {}
        _ => return Ok(false),
    }
    let bom = if text.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    };
    let body = &text[bom.len()..];
    let de = toml::de::DeTable::parse(body)
        .or_else(|e| invalid(format!("{CONFIG} is not valid TOML: {}", e.message())))?;
    let mut cur = de.get_ref();
    let mut spans = Vec::new();
    for (i, key) in TRUSTED_MODS.iter().enumerate() {
        let Some((_, v)) = cur
            .iter()
            .find(|(k, _)| k.get_ref().eq_ignore_ascii_case(key))
        else {
            return invalid("trusted_mods could not be located".into());
        };
        match v.get_ref() {
            toml::de::DeValue::Table(t) if i < 2 => cur = t,
            toml::de::DeValue::Array(a) if i == 2 => {
                spans = (a.iter())
                    .filter(|e| matches!(e.get_ref(), toml::de::DeValue::String(n) if n.eq_ignore_ascii_case(ALPHA_FOLDER)))
                    .map(|e| e.span())
                    .collect();
            }
            _ => return invalid("trusted_mods could not be located".into()),
        }
    }
    let mut edited = body.to_owned();
    for span in spans.into_iter().rev() {
        cut_entry(&mut edited, span);
    }
    let mut expected = old;
    let names = trusted_mods_mut(&mut expected)
        .ok_or_else(|| Refusal::ConfigInvalid("trusted_mods could not be located".into()))?;
    names.retain(|v| !trusts_alpha(v));
    if parse_config(&edited)? != expected {
        return invalid(format!(
            "removing {ALPHA_FOLDER} from trusted_mods would change other settings"
        ));
    }
    check_global_config(&expected, false)?;
    replace_config(
        &at(d2r, CONFIG),
        text.as_bytes(),
        format!("{bom}{edited}").as_bytes(),
    )?;
    Ok(true)
}

fn trusted_mods_mut(t: &mut Table) -> Option<&mut Vec<Value>> {
    let mut cur = t;
    for key in &TRUSTED_MODS[..2] {
        cur = (cur.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key))?.1).as_table_mut()?;
    }
    let key = TRUSTED_MODS[2];
    (cur.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key))?.1).as_array_mut()
}

/// Cuts the array entry at `span` with its comma (the one after it, else the one
/// before it on its line), and the whole line when nothing else is on it.
fn cut_entry(text: &mut String, span: std::ops::Range<usize>) {
    let b = text.as_bytes();
    let blank = |i: usize| matches!(b.get(i), Some(b' ' | b'\t'));
    let (mut start, mut end) = (span.start, span.end);
    let mut after = end;
    while blank(after) {
        after += 1;
    }
    if b.get(after) == Some(&b',') {
        end = after + 1;
        while blank(end) {
            end += 1;
        }
    } else {
        let mut before = start;
        while before > 0 && blank(before - 1) {
            before -= 1;
        }
        if before > 0 && b[before - 1] == b',' {
            start = before - 1;
        }
    }
    let mut line = start;
    while line > 0 && blank(line - 1) {
        line -= 1;
    }
    let line_break = [&b"\r\n"[..], b"\n"]
        .into_iter()
        .find(|n| b[end..].starts_with(n));
    if let Some(n) = line_break.filter(|_| line == 0 || b[line - 1] == b'\n') {
        start = line;
        end += n.len();
    }
    text.replace_range(start..end, "");
}

/// Replaces `path`, which held `was`, with `now`: written beside it and renamed over
/// it, and only if it still holds `was` just before the rename.
fn replace_config(path: &Path, was: &[u8], now: &[u8]) -> Result<(), Refusal> {
    use std::io::Write;
    let failed = |e| io("updating the loader configuration", e);
    // A unique sibling belongs to this launch only. Never unlink an existing file.
    let nonce = sync::random_hex().map_err(|_| Refusal::Io("no system randomness".into()))?;
    let tmp = path.with_file_name(format!(".pd2r-{nonce}.tmp"));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(failed)?;
    let result = (|| {
        f.write_all(now)
            .and_then(|()| f.sync_all())
            .map_err(failed)?;
        drop(f);
        // Deny concurrent writers while comparing and replacing on Windows.
        // Share delete so the atomic rename can replace the old file.
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const SHARE_READ_DELETE: u32 = 1 | 4;
            opts.share_mode(SHARE_READ_DELETE);
        }
        let mut current = opts.open(path).map_err(failed)?;
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut current, &mut bytes).map_err(failed)?;
        if bytes != was {
            return invalid(format!("{CONFIG} changed while it was updated; try again"));
        }
        fs::rename(&tmp, path).map_err(failed)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    if fs::read(path).map_err(failed)? != now {
        return invalid(format!("{CONFIG} changed while it was updated; try again"));
    }
    Ok(())
}

/// The value at `path` (keys compared ignoring ASCII case), `None` when absent. Two
/// keys that differ only in case, or a non-table on the way, are ambiguous.
fn lookup<'t>(table: &'t Table, path: &[&str]) -> Result<Option<&'t Value>, Refusal> {
    let mut cur = table;
    for (i, key) in path.iter().enumerate() {
        let name = path[..=i].join(".");
        let mut hits = cur.iter().filter(|(k, _)| k.eq_ignore_ascii_case(key));
        let Some((_, value)) = hits.next() else {
            return Ok(None);
        };
        if hits.next().is_some() {
            return invalid(format!("{name} is set twice"));
        }
        if i + 1 == path.len() {
            return Ok(Some(value));
        }
        match value {
            Value::Table(t) => cur = t,
            _ => return invalid(format!("{name} is not a table")),
        }
    }
    Ok(None)
}

fn flag(table: &Table, path: &[&str]) -> Result<Option<bool>, Refusal> {
    match lookup(table, path)? {
        None => Ok(None),
        Some(Value::Boolean(b)) => Ok(Some(*b)),
        Some(_) => invalid(format!("{} must be true or false", path.join("."))),
    }
}

/// Absent keys take the [`ALPHA_LOADER`] defaults, which are safe: console off, mod
/// extensions loaded and asked about, `trusted_mods = []`. With `alpha_trusted_ok`,
/// an exact `PD2RLeague` entry (which [`untrust_alpha`] removes) is let through.
fn check_global_config(t: &Table, alpha_trusted_ok: bool) -> Result<(), Refusal> {
    if flag(t, &["d2rloader", "developer", "enable_console"])? == Some(true) {
        return Err(Refusal::DebugEnabled("enable_console".into()));
    }
    let args = match lookup(t, &["d2rloader", "launch_arguments"])? {
        None => Vec::new(),
        Some(Value::String(s)) => vec![s.as_str()],
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str())
            .collect::<Option<Vec<_>>>()
            .map_or_else(|| invalid("launch_arguments must be text".into()), Ok)?,
        Some(_) => return invalid("launch_arguments must be text".into()),
    };
    for token in args.iter().flat_map(|a| a.split_whitespace()) {
        let token = token.to_ascii_lowercase();
        if token.contains("debug") {
            return Err(Refusal::DebugEnabled("launch_arguments".into()));
        }
        if token.trim_start_matches(['-', '/']) == "mod" {
            return invalid("launch_arguments names a mod".into());
        }
    }
    for key in ["allow_mod_extensions", "ask_before_mod_extensions"] {
        if flag(t, &["d2rloader", "advanced", key])? == Some(false) {
            return Err(Refusal::ModExtensionsUnchecked(key.into()));
        }
    }
    match lookup(t, &TRUSTED_MODS)? {
        None => {}
        Some(Value::Array(names)) => {
            for name in names
                .iter()
                .filter(|n| !(alpha_trusted_ok && trusts_alpha(n)))
            {
                let Some(name) = name.as_str() else {
                    return invalid("trusted_mods must list mod names".into());
                };
                // Windows ignores case and trailing dots and spaces in folder names.
                let name = name.trim().trim_end_matches(['.', ' ']);
                if name.eq_ignore_ascii_case(ALPHA_FOLDER) || name.contains(['*', '?']) {
                    return Err(Refusal::ModExtensionsUnchecked("trusted_mods".into()));
                }
            }
        }
        Some(_) => return invalid("trusted_mods must be a list".into()),
    }
    Ok(())
}

fn find<'m>(m: &'m ReleaseManifest, rel: &str) -> Option<&'m ExpectedFile> {
    m.inventory
        .files()
        .iter()
        .find(|f| f.path.as_str().eq_ignore_ascii_case(rel))
}

/// Every loadable plugin and patch in the Alpha folder is a release file with the
/// release's bytes, and every release plugin and patch is present.
fn check_extensions(root: &Path, alpha: &ReleaseManifest) -> Result<(), Refusal> {
    for (dir, ext) in [(PLUGINS, "dll"), (PATCHES, "json")] {
        for name in loadable(&at(root, dir), ext)? {
            let rel = format!("{dir}/{name}");
            if find(alpha, &rel).is_none() {
                return Err(Refusal::UnapprovedFile(rel));
            }
        }
    }
    for f in extensions(alpha) {
        if !file_matches(&at(root, f.path.as_str()), f)? {
            return Err(Refusal::MissingFile(f.path.as_str().to_owned()));
        }
    }
    Ok(())
}

/// Controller QOL's shared settings, a managed release file the plugin rewrites at
/// its first start.
const QOL_CONFIG: &str = "d2rloader/config/controller-qol-updates.toml";
/// The note Controller QOL puts at the top of [`QOL_CONFIG`] when it moves the
/// release's per-skill `[aim.*]` sections into the player's skill profile.
const QOL_MOVED: &[u8] =
    b"# Skills moved to config/controller-qol-skills/. Edit the active mod profile there.\n\
# Shared controls below are unchanged. Original skill sections are backed up.\n";

fn is_release(bytes: &[u8], f: &ExpectedFile) -> bool {
    bytes.len() as u64 == f.size && Sha256::digest(bytes).as_slice() == f.sha256.as_bytes()
}

fn lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split_inclusive(|&b| b == b'\n')
}

fn is_note(line: &[u8]) -> bool {
    let t = line.trim_ascii();
    t.is_empty() || t.starts_with(b"#")
}

/// The release's bytes of managed file `f` when the file on disk is not them but one
/// of the two startup rewrites seen on the real loader and plugin (#346); `None`
/// otherwise, and for every other file. Each rewrite is undone exactly and the result
/// must have the release's size and SHA-256, so no setting can differ.
/// - D2RLoader adds comment lines, blank lines and tables holding only comments to
///   Alpha's `d2rloader.toml`. With those removed the file must be the release's, and
///   it must parse to the release's settings apart from those empty tables.
/// - Controller QOL puts [`QOL_MOVED`] on top of [`QOL_CONFIG`] and moves its
///   trailing `[aim.*]` sections (and their leading comments) into the player's skill
///   profile, keeping the original beside it as `controller-qol-updates.toml.*.bak`.
///   That backup must be the release's, and the file exactly the note followed by the
///   backup up to those sections.
fn rewritten(root: &Path, f: &ExpectedFile) -> Result<Option<Vec<u8>>, Refusal> {
    let rel = f.path.as_str();
    let loader = rel.eq_ignore_ascii_case(CONFIG);
    if !loader && !rel.eq_ignore_ascii_case(QOL_CONFIG) {
        return Ok(None);
    }
    let path = at(root, rel);
    let bytes = match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => fs::read(&path).map_err(|e| io("reading a managed file", e))?,
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io("reading a managed file", e)),
    };
    Ok(if loader {
        Some(loader_original(&bytes)).filter(|o| is_release(o, f) && same_settings(&bytes, o))
    } else {
        qol_original(&path, &bytes, f)?
    })
}

/// `bytes` without comment and blank lines, then without table headers left with no
/// key below them.
fn loader_original(bytes: &[u8]) -> Vec<u8> {
    let kept: Vec<_> = lines(bytes).filter(|l| !is_note(l)).collect();
    let header = |l: &[u8]| l.trim_ascii().starts_with(b"[");
    (kept.iter().enumerate())
        .filter(|(i, l)| !header(l) || kept.get(i + 1).is_some_and(|n| !header(n)))
        .flat_map(|(_, l)| l.iter().copied())
        .collect()
}

/// Both parse as TOML to the same settings once empty tables are dropped.
fn same_settings(a: &[u8], b: &[u8]) -> bool {
    fn prune(t: &mut Table) {
        t.retain(|_, v| match v {
            Value::Table(inner) => {
                prune(inner);
                !inner.is_empty()
            }
            _ => true,
        });
    }
    let parse = |b: &[u8]| {
        let mut t = std::str::from_utf8(b).ok()?.parse::<Table>().ok()?;
        prune(&mut t);
        Some(t)
    };
    parse(a).is_some_and(|t| Some(t) == parse(b))
}

/// The release's [`QOL_CONFIG`] from a backup beside it, when `bytes` is Controller
/// QOL's migration of exactly that backup.
fn qol_original(path: &Path, bytes: &[u8], f: &ExpectedFile) -> Result<Option<Vec<u8>>, Refusal> {
    if !bytes.starts_with(QOL_MOVED) {
        return Ok(None);
    }
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(None);
    };
    let prefix = format!("{}.", name.to_string_lossy()).to_ascii_lowercase();
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => return Err(io("reading the configuration folder", e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| io("reading the configuration folder", e))?;
        let n = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !(n.starts_with(&prefix) && n.ends_with(".bak")) {
            continue;
        }
        let backup = fs::read(entry.path()).map_err(|e| io("reading a backup", e))?;
        if is_release(&backup, f)
            && qol_migrated(&backup).is_some_and(|m| bytes[QOL_MOVED.len()..] == *m)
        {
            return Ok(Some(backup));
        }
    }
    Ok(None)
}

/// `original` without its trailing `[aim.*]` sections and the comment and blank lines
/// just above them; `None` when another table follows them.
fn qol_migrated(original: &[u8]) -> Option<&[u8]> {
    let all: Vec<_> = lines(original).collect();
    let aim = |l: &[u8]| l.trim_ascii().starts_with(b"[aim.");
    let Some(mut first) = all.iter().position(|l| aim(l)) else {
        return Some(original);
    };
    let later_table = all[first..]
        .iter()
        .any(|l| l.trim_ascii().starts_with(b"[") && !aim(l));
    if later_table {
        return None;
    }
    while first > 0 && is_note(all[first - 1]) {
        first -= 1;
    }
    Some(&original[..all[..first].iter().map(|l| l.len()).sum::<usize>()])
}

/// Alpha's own `d2rloader.toml` is the release's managed file and sets only
/// `[d2rcore.*]` tables and, in `[d2rloader.advanced]`, `entity_pool_mb` (integer) and
/// `suppress_global_extensions` (boolean; global extensions refuse Alpha anyway).
/// Anything else could override what [`check_global_config`] checked.
fn check_mod_config(root: &Path, alpha: &ReleaseManifest) -> Result<(), Refusal> {
    let f = find(alpha, CONFIG).ok_or_else(|| Refusal::MissingFile(CONFIG.into()))?;
    let path = at(root, f.path.as_str());
    let bytes = if file_matches(&path, f)? {
        fs::read(&path).map_err(|e| io("reading the mod configuration", e))?
    } else {
        rewritten(root, f)?.ok_or_else(|| Refusal::MissingFile(CONFIG.into()))?
    };
    let unsafe_key = |k: String| Err(Refusal::ModConfigUnsafe(k));
    let Some(table) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|t| t.parse::<Table>().ok())
    else {
        return unsafe_key("not valid TOML".into());
    };
    for (key, value) in &table {
        match (key.to_ascii_lowercase().as_str(), value) {
            ("d2rcore", Value::Table(_)) => {}
            ("d2rloader", Value::Table(loader)) => {
                for (key2, value2) in loader {
                    let Value::Table(advanced) = value2 else {
                        return unsafe_key(format!("d2rloader.{key2}"));
                    };
                    if !key2.eq_ignore_ascii_case("advanced") {
                        return unsafe_key(format!("d2rloader.{key2}"));
                    }
                    for (key3, value3) in advanced {
                        let ok = match key3.as_str() {
                            "entity_pool_mb" => value3.is_integer(),
                            "suppress_global_extensions" => value3.is_bool(),
                            _ => false,
                        };
                        if !ok {
                            return unsafe_key(format!("d2rloader.advanced.{key3}"));
                        }
                    }
                }
            }
            _ => return unsafe_key(key.clone()),
        }
    }
    Ok(())
}

/// The packed `PD2RLeague.mpq` is a regular file (not a link or junction) with the
/// size and SHA-256 recorded when its every member was verified against the release
/// (#352), or one the installed-file record vouches for by size and modified time.
fn check_mpq(
    root: &Path,
    alpha: &ReleaseManifest,
    receipt: crate::state::PackedArchive,
    trusted: record::Stamps,
) -> Result<(), Refusal> {
    let name = crate::install::packed::name(alpha.mod_folder());
    let path = at(root, &name);
    let regular = fs::symlink_metadata(&path).is_ok_and(|m| m.is_file());
    let want = OnDisk::File((receipt.size, *receipt.sha256.as_bytes()));
    if !regular || Files::trusting(trusted).on_disk(&path, &name)? != want {
        return Err(Refusal::MissingFile(name));
    }
    Ok(())
}

/// Both `modinfo.json` files have the release's bytes and name `PD2RLeague` with
/// savepath `PD2RLeague`. Packed, the data folder's is read from the MPQ.
fn check_modinfo(root: &Path, alpha: &ReleaseManifest, packed: bool) -> Result<(), Refusal> {
    let data = format!("{}.mpq/", alpha.mod_folder());
    for rel in modinfo_paths(alpha) {
        let f = find(alpha, &rel).ok_or_else(|| Refusal::MissingFile(rel.clone()))?;
        let path = at(root, f.path.as_str());
        let bytes = match strip_ci(f.path.as_str(), &data).filter(|_| packed) {
            Some(member) => {
                let mpq = at(root, &crate::install::packed::name(alpha.mod_folder()));
                let bytes = crate::install::packed::read_member(&mpq, member)?;
                let sha = hex(&Sha256::digest(&bytes));
                if bytes.len() as u64 != f.size || sha != f.sha256.to_string() {
                    return Err(Refusal::MissingFile(rel));
                }
                bytes
            }
            None if !file_matches(&path, f)? => return Err(Refusal::MissingFile(rel)),
            None => fs::read(&path).map_err(|e| io("reading modinfo.json", e))?,
        };
        if !names_alpha(&bytes) {
            return Err(Refusal::NotAlphaRelease(format!(
                "{rel} does not name {ALPHA_FOLDER} with savepath {ALPHA_FOLDER}/"
            )));
        }
    }
    Ok(())
}

/// Whether `modinfo` is JSON naming [`ALPHA_FOLDER`] with savepath `PD2RLeague/`.
fn names_alpha(modinfo: &[u8]) -> bool {
    let doc = serde_json::from_slice::<serde_json::Value>(modinfo).ok();
    let text = |k: &str| doc.as_ref()?.get(k)?.as_str().map(str::to_owned);
    text("name").as_deref() == Some(ALPHA_FOLDER)
        && text("savepath")
            .is_some_and(|p| p.trim_end_matches('/').eq_ignore_ascii_case(ALPHA_FOLDER))
}

/// A file in the mod's data folder overrides game data, so only release files may be there.
fn check_data_folder(root: &Path, alpha: &ReleaseManifest) -> Result<(), Refusal> {
    let data = format!("{}.mpq", alpha.mod_folder());
    let dir = at(root, &data);
    match fs::symlink_metadata(&dir) {
        Ok(m) if real_dir(&m) => {}
        _ => return Err(Refusal::MissingFile(data)),
    }
    release_only(&dir, &data, alpha)
}

/// Refuses any entry under `dir` that is not a release file or a real folder; a link
/// or junction is refused, as the game would follow it.
fn release_only(dir: &Path, prefix: &str, alpha: &ReleaseManifest) -> Result<(), Refusal> {
    for entry in fs::read_dir(dir).map_err(|e| io("reading the data folder", e))? {
        let entry = entry.map_err(|e| io("reading the data folder", e))?;
        let rel = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        let meta = entry
            .metadata()
            .map_err(|e| io("reading the data folder", e))?;
        if real_dir(&meta) {
            release_only(&entry.path(), &rel, alpha)?;
        } else if !meta.is_file() || find(alpha, &rel).is_none() {
            return Err(Refusal::UnapprovedFile(rel));
        }
    }
    Ok(())
}

/// D2R builds Alpha League runs on: build name and the on-disk `D2R.exe` PE
/// TimeDateStamp (the in-memory image's differs). Released manifests omit
/// `pe_timestamp`, so Alpha requires the stamp from here; Standard keeps #285.
pub const ALPHA_GAME_BUILDS: &[(&str, u32)] = &[("3.4.95032", 0x6ad8_1202)];

/// The installed `D2R.exe` is a build in [`ALPHA_GAME_BUILDS`] that the Alpha
/// release also lists. Whole-file hashes are not compared (Steam and Battle.net
/// differ); an unknown build refuses Alpha.
pub fn check_game_build(d2r: &Path, alpha: &ReleaseManifest) -> Result<(), Refusal> {
    let stamp = crate::game::readiness::pe_timestamp(&d2r.join("D2R.exe"));
    let ok = ALPHA_GAME_BUILDS.iter().any(|(build, t)| {
        stamp == Some(*t)
            && alpha
                .compatibility
                .game_builds
                .iter()
                .any(|b| b.build == *build && b.pe_timestamp.is_none_or(|p| p == *t))
    });
    if ok {
        Ok(())
    } else {
        Err(Refusal::GameBuildUnsupported(format!(
            "D2R.exe stamp {stamp:#x?} is not a supported Alpha League build"
        )))
    }
}

pub(crate) mod held;
pub mod league;
pub mod sync;
#[cfg(test)]
pub(crate) mod tests;
