//! Fixture products, a local fixture HTTP server and disposable installations for
//! integration tests (#38). Include it with `mod support;` from a file in `tests/`.
//!
//! Nothing here touches a real D2R installation: every directory lives under a
//! fresh [`tempfile::TempDir`], and every product root carries the
//! [`DISPOSABLE_SENTINEL`] so [`WriteGuard::check`] accepts it.
//!
//! # Fixture releases
//!
//! Sources live in `fixtures/products/`: `base.json` holds the manifest fields all
//! releases share, `<release_id>/release.json` overrides top-level keys, and
//! `<release_id>/payload/` is the file tree. `shipped_defaults` and `empty_dirs`
//! in the JSON drive ownership and empty directories; sizes, hashes, `files` and
//! `archive` are computed. Every archive is a real 7z built with the bundled
//! pinned 7-Zip in the published layout (one top-level `install_root` folder, such
//! as `PD2R/`, holding the tree), and every manifest passes
//! [`ReleaseManifest::parse`].
//!
//! | [`release`] name | What it is |
//! | --- | --- |
//! | [`PD2R_1`] | Baseline. Shipped defaults `d2rloader/config.ini` and [`LOOT_FILTER`], empty dir `d2rloader/patches`, an empty file, `retired.txt`. |
//! | [`PD2R_2`] | Update of 1: `armor.txt`, the plugin and the loot filter default change; `weapons.txt` added; `retired.txt` dropped; `config.ini` unchanged. |
//! | [`PD2R_3`] | Save-breaking release (ADR 0001) after 2; `config.ini` default changes. |
//! | [`FOREVER_1`] | A second product (`mods/Forever`), for "other products untouched". |
//! | [`PD2R_REAL_LAYOUT`] | The published PD2R tree (`mods/PD2Resurrected`: `PD2Resurrected.mpq/`, `modinfo.json`, `d2rloader/{metadata.json,config,plugins}`) with fake bytes. Shipped defaults `d2rloader/config/{d2rloader.toml,filter.json}`; required TOML setting `d2rcore.save_format.mode = "extended"`. |
//!
//! [`pack_release`] returns a schema-4 release (#295) whose packs are real 7z files
//! (see [`PACK_RELEASES`]); [`FixtureServer::serve_packs`] serves them.
//!
//! [`malicious`] returns [`PD2R_1`] with a hostile archive (see [`Malice`]) whose
//! manifest `archive.size`/`sha256` match the hostile bytes, so download
//! verification passes and only extraction can refuse it. Its `release_id` is
//! `pd2r-fixture-1-malicious-<kind>`.
//!
//! Manifest URLs are public-looking (`https://fixtures.example.org/...`) because
//! the catalog rejects local hosts and ports. To download, point the archive at
//! the fixture server with [`FixtureServer::serve`], which returns the
//! [`Archive`] to pass to the downloader.
//!
//! # Player files
//!
//! [`edit_loot_filter`] turns the shipped default into an edited player file, and
//! [`add_unknown_plugin`] writes [`UNKNOWN_PLUGIN`], an optional plugin no
//! manifest lists. Both return the bytes written so tests can assert they survive.
//!
//! # Fixture server
//!
//! [`FixtureServer::start`] serves HTTPS on `127.0.0.1` with a fresh self-signed
//! certificate ([`FixtureServer::cert_der`], [`FixtureServer::tls_config`]).
//! [`FixtureServer::route`] sets a path's standing [`Reply`];
//! [`FixtureServer::once`] queues replies used before it (fail first, then
//! succeed). Unrouted paths answer 404. [`FixtureServer::hits`] lists requested
//! paths in order. Injectable failures: [`Reply::Truncated`], [`Reply::Delayed`],
//! [`Reply::WrongHash`], [`Reply::RedirectToHttp`], [`Reply::Status`] (5xx) and
//! [`Reply::Reset`] (TCP RST mid-body).
//!
//! To download from this server, build the downloader with
//! `Downloader::with_tls(server.tls_config())` ([`FixtureServer::tls_config`]).
//!
//! # Example
//!
//! ```ignore
//! let release = support::release(support::PD2R_1);
//! let server = support::FixtureServer::start();
//! let archive = server.serve(&release);          // Archive with a local URL
//! let game = support::DisposableGame::new();
//! let root = game.product_root(&release);        // empty root with sentinel
//! let guard = WriteGuard::check(&root).unwrap();
//! ```
#![allow(dead_code)] // Each test crate uses a different part of the harness.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use resurrected_launcher_lib::catalog::{Archive, ReleaseManifest};
use resurrected_launcher_lib::contract::{Sha256Digest, DISPOSABLE_SENTINEL};
use resurrected_launcher_lib::install::extract::SevenZip;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[allow(unused_imports)] // Not every test crate guards a root itself.
pub use resurrected_launcher_lib::contract::WriteGuard;

pub const PD2R_1: &str = "pd2r-fixture-1";
pub const PD2R_2: &str = "pd2r-fixture-2";
pub const PD2R_3: &str = "pd2r-fixture-3";
pub const FOREVER_1: &str = "forever-fixture-1";
/// PD2R with the published PD2Resurrected archive layout and fake bytes.
pub const PD2R_REAL_LAYOUT: &str = "pd2r-real-layout-1";
/// The Alpha League profile's release (#326): `mods/PD2RLeague`, its own saves.
pub const PD2R_LEAGUE_1: &str = "pd2r-league-fixture-1";
pub const ALL_RELEASES: [&str; 6] = [
    PD2R_1,
    PD2R_2,
    PD2R_3,
    FOREVER_1,
    PD2R_REAL_LAYOUT,
    PD2R_LEAGUE_1,
];

/// Shipped default loot filter of the PD2R fixture releases.
pub const LOOT_FILTER: &str = "lootfilter/default.filter";
/// An optional plugin the player added; unknown to every manifest.
pub const UNKNOWN_PLUGIN: &str = "d2rloader/plugins/player-optional.dll";

const FIXTURE_HOST: &str = "https://fixtures.example.org";

fn products_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/products")
}

fn seven_zip_exe() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/7zip/7za.exe")
}

/// The bundled, pin-checked 7-Zip.
pub fn seven_zip() -> SevenZip {
    SevenZip::bundled(&seven_zip_exe()).expect("pinned 7-Zip is bundled")
}

pub fn sha256(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::from_bytes(Sha256::digest(bytes).into()).expect("not all zero")
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A built fixture release: validated manifest, its exact bytes, the 7z archive
/// and the payload it unpacks to.
#[derive(Debug, Clone)]
pub struct FixtureRelease {
    pub manifest: ReleaseManifest,
    pub manifest_json: Vec<u8>,
    /// Empty for a pack-only release.
    pub archive: Vec<u8>,
    /// Schema 4: the 7z bytes of `manifest.packs[i]`. Empty in schema 3.
    pub packs: Vec<Vec<u8>>,
    /// Manifest-relative path to bytes, exactly the manifest `files`.
    pub payload: BTreeMap<String, Vec<u8>>,
}

impl FixtureRelease {
    pub fn release_id(&self) -> &str {
        &self.manifest.release_id
    }

    /// Path of the archive on the fixture server.
    pub fn archive_path(&self) -> String {
        format!("/{}.7z", self.release_id())
    }

    pub fn manifest_path(&self) -> String {
        format!("/{}/release-manifest.json", self.release_id())
    }
}

/// A hostile archive entry added to [`PD2R_1`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Malice {
    /// `..\evil.txt`.
    Traversal,
    /// `C:\evil.txt`.
    Absolute,
    /// `PD2R.MPQ\MODINFO.JSON` beside `PD2R.mpq/modinfo.json`.
    CaseConflict,
    /// `evil.txt`, a file the manifest does not list.
    Unlisted,
    /// `jn`, a directory junction (reparse point) stored with `-snl`.
    Junction,
    /// `evil.txt` at the archive top level, beside the top folder.
    Stray,
    /// The tree at the archive root, without the top folder.
    Flat,
}

impl Malice {
    pub const ALL: [Malice; 7] = [
        Self::Traversal,
        Self::Absolute,
        Self::CaseConflict,
        Self::Unlisted,
        Self::Junction,
        Self::Stray,
        Self::Flat,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Traversal => "traversal",
            Self::Absolute => "absolute",
            Self::CaseConflict => "case-conflict",
            Self::Unlisted => "unlisted",
            Self::Junction => "junction",
            Self::Stray => "stray",
            Self::Flat => "flat",
        }
    }
}

/// A fixture release from `fixtures/products/<name>`. Built once per test process.
pub fn release(name: &str) -> FixtureRelease {
    cached(name, None)
}

/// [`PD2R_1`] with a hostile archive; see [`Malice`].
pub fn malicious(malice: Malice) -> FixtureRelease {
    cached(PD2R_1, Some(malice))
}

fn cached(name: &str, malice: Option<Malice>) -> FixtureRelease {
    type Cache = Mutex<HashMap<(String, Option<Malice>), FixtureRelease>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let key = (name.to_owned(), malice);
    // Built under the lock: racing cold-cache builds would give one release two archives.
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap();
    cache
        .entry(key)
        .or_insert_with(|| build(name, malice))
        .clone()
}

fn read_json(path: &Path) -> Value {
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn read_tree(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if entry.file_type().unwrap().is_dir() {
            read_tree(&entry.path(), &rel, out);
        } else {
            out.insert(rel, fs::read(entry.path()).unwrap());
        }
    }
}

fn strings(value: Option<Value>) -> Vec<String> {
    serde_json::from_value(value.unwrap_or(json!([]))).unwrap()
}

fn write_tree(root: &Path, payload: &BTreeMap<String, Vec<u8>>, empty_dirs: &[String]) {
    for (rel, bytes) in payload {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    for dir in empty_dirs {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
}

fn run_7z(cwd: &Path, args: &[&str]) {
    let out = Command::new(seven_zip_exe())
        .current_dir(cwd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "7-Zip {args:?}: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

pub fn junction(link: &Path, target: &Path) {
    // A junction needs no privilege, unlike a symlink.
    let status = Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(link)
        .arg(target)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J failed");
}

/// The 7z archive of `payload` plus `empty_dirs` in the published layout: one
/// top-level `top` folder (the `install_root` folder) holding the tree, with
/// `malice` applied.
pub fn archive(
    top: &str,
    payload: &BTreeMap<String, Vec<u8>>,
    empty_dirs: &[String],
    malice: Option<Malice>,
) -> Vec<u8> {
    let work = tempfile::tempdir().unwrap();
    let tree = work.path().join("tree");
    let folder = tree.join(top);
    write_tree(&folder, payload, empty_dirs);
    let mut add = vec!["a", "-t7z", "-bso0", "-bsp0"];
    match malice {
        Some(Malice::Junction) => {
            junction(&folder.join("jn"), &folder.join("lootfilter"));
            add.push("-snl");
        }
        Some(Malice::Stray) => fs::write(tree.join("evil.txt"), b"evil").unwrap(),
        Some(Malice::Flat) => {}
        Some(_) => fs::write(folder.join("evil.txt"), b"evil").unwrap(),
        None => {}
    }
    // Flat: the pre-#67 layout, the tree at the archive root without its folder.
    let packed = if malice == Some(Malice::Flat) {
        folder
    } else {
        tree
    };
    add.extend(["--", "../out.7z", "*"]);
    run_7z(&packed, &add);
    let out = packed.parent().unwrap().join("out.7z");
    let evil = format!("{top}\\evil.txt");
    let renamed = match malice {
        Some(Malice::Traversal) => Some("..\\evil.txt".to_owned()),
        Some(Malice::Absolute) => Some("C:\\evil.txt".to_owned()),
        Some(Malice::CaseConflict) => Some(format!("{top}\\PD2R.MPQ\\MODINFO.JSON")),
        _ => None,
    };
    if let Some(to) = renamed {
        let dir = out.parent().unwrap();
        run_7z(dir, &["rn", "-t7z", "-bso0", "out.7z", &evil, &to]);
    }
    fs::read(out).unwrap()
}

fn build(name: &str, malice: Option<Malice>) -> FixtureRelease {
    let dir = products_dir();
    let mut doc = read_json(&dir.join("base.json"));
    let Value::Object(over) = read_json(&dir.join(name).join("release.json")) else {
        panic!("{name}/release.json is not an object");
    };
    // Shallow merge: a release replaces whole top-level keys.
    doc.as_object_mut().unwrap().extend(over);
    let shipped = strings(doc.as_object_mut().unwrap().remove("shipped_defaults"));
    let empty_dirs = strings(doc.get("empty_dirs").cloned());

    let mut payload = BTreeMap::new();
    read_tree(&dir.join(name).join("payload"), "", &mut payload);
    let install_root = doc["install_root"].as_str().unwrap();
    let top = install_root.strip_prefix("mods/").unwrap().to_owned();
    let archive = archive(&top, &payload, &empty_dirs, malice);

    if let Some(m) = malice {
        doc["release_id"] = json!(format!("{name}-malicious-{}", m.name()));
    }
    let release_id = doc["release_id"].as_str().unwrap().to_owned();
    let product_id = doc["product_id"].as_str().unwrap().to_owned();
    doc["files"] = payload
        .iter()
        .map(|(path, bytes)| {
            let ownership = if shipped.contains(path) {
                "shipped_default"
            } else {
                "managed"
            };
            json!({ "path": path, "size": bytes.len(), "sha256": hex(bytes), "ownership": ownership })
        })
        .collect();
    doc["archive"] = json!({
        "url": format!("{FIXTURE_HOST}/{product_id}/{release_id}.7z"),
        "format": "7z",
        "size": archive.len(),
        "sha256": hex(&archive),
        "file_count": payload.len(),
        "total_size": payload.values().map(Vec::len).sum::<usize>(),
    });
    let manifest_json = serde_json::to_vec_pretty(&doc).unwrap();
    let manifest = ReleaseManifest::parse(&manifest_json)
        .unwrap_or_else(|e| panic!("fixture {release_id} fails validation: {e:?}"));
    FixtureRelease {
        manifest,
        manifest_json,
        archive,
        packs: Vec::new(),
        payload,
    }
}

// ---- schema-4 pack releases (#295) ----

pub const PACK_1: &str = "pd2r-packs-1";
pub const PACK_2: &str = "pd2r-packs-2";
pub const PACK_3: &str = "pd2r-packs-3";
pub const PACK_4: &str = "pd2r-packs-4";
pub const PACK_5: &str = "pd2r-packs-5";

pub const LAYOUT_ACT1: &str = "PD2R.mpq/data/global/tiles/act1/town.ds1";
pub const LAYOUT_ACT2: &str = "PD2R.mpq/data/global/tiles/act2/town.ds1";
pub const ART_ACT1: &str = "PD2R.mpq/data/hd/act1/town.texture";
pub const ART_ACT2: &str = "PD2R.mpq/data/hd/act2/well.texture";

/// The pack release chain, in publishing order. Each is [`PD2R_1`]'s payload plus
/// two layouts and two art files, grouped into packs `core` (PD2R_1's files),
/// `layouts`, `art-act1` and `art-act2`:
///
/// | Release | Change from the one before |
/// | --- | --- |
/// | [`PACK_1`] | (base) |
/// | [`PACK_2`] | [`LAYOUT_ACT1`] edited: only `layouts` is new |
/// | [`PACK_3`] | [`ART_ACT1`] edited: only `art-act1` is new |
/// | [`PACK_4`] | [`ART_ACT2`] deleted: `art-act2` is gone, nothing is new |
/// | [`PACK_5`] | [`PACK_3`]'s files again: nothing is new |
///
/// A pack is served at `/pd2r/<first release holding it>/pack-<content_id>.7z`,
/// so later releases reuse earlier tags like a real publish.
pub const PACK_RELEASES: [&str; 5] = [PACK_1, PACK_2, PACK_3, PACK_4, PACK_5];

/// A schema-4 release of [`PACK_RELEASES`]. Built once per test process.
pub fn pack_release(id: &str) -> FixtureRelease {
    static CHAIN: OnceLock<Vec<FixtureRelease>> = OnceLock::new();
    CHAIN
        .get_or_init(build_pack_chain)
        .iter()
        .find(|r| r.release_id() == id)
        .unwrap_or_else(|| panic!("{id} is not a pack release"))
        .clone()
}

pub fn mpq_pack_release(id: &str) -> FixtureRelease {
    static CHAIN: OnceLock<Vec<FixtureRelease>> = OnceLock::new();
    CHAIN
        .get_or_init(|| build_pack_chain_for("PD2Resurrected"))
        .iter()
        .find(|r| r.release_id() == id)
        .unwrap()
        .clone()
}

/// The pack group of a manifest path.
fn pack_group(path: &str) -> &'static str {
    if path.contains("/tiles/") {
        "layouts"
    } else if path.contains("/hd/act1/") {
        "art-act1"
    } else if path.contains("/hd/act2/") {
        "art-act2"
    } else {
        "core"
    }
}

fn pack_payload(id: &str) -> BTreeMap<String, Vec<u8>> {
    let mut p = release(PD2R_1).payload;
    p.insert(LAYOUT_ACT1.into(), b"act 1 town layout v1".to_vec());
    p.insert(LAYOUT_ACT2.into(), b"act 2 town layout v1".to_vec());
    p.insert(ART_ACT1.into(), vec![0xa1; 4096]);
    p.insert(ART_ACT2.into(), vec![0xa2; 4096]);
    if id != PACK_1 {
        p.insert(LAYOUT_ACT1.into(), b"act 1 town layout v2, edited".to_vec());
    }
    if id != PACK_1 && id != PACK_2 {
        p.insert(ART_ACT1.into(), vec![0xb1; 4096]);
    }
    if id == PACK_4 {
        p.remove(ART_ACT2);
    }
    p
}

fn build_pack_chain() -> Vec<FixtureRelease> {
    build_pack_chain_for("PD2R")
}

fn build_pack_chain_for(top: &str) -> Vec<FixtureRelease> {
    let dir = products_dir();
    let mut base = read_json(&dir.join("base.json"));
    let shipped = strings(base.as_object_mut().unwrap().remove("shipped_defaults"));
    base["install_root"] = json!(format!("mods/{top}"));
    // content_id -> (URL path, 7z bytes); the first release holding it wins.
    let mut published: BTreeMap<String, (String, Vec<u8>)> = BTreeMap::new();
    let mut out = Vec::new();
    for (n, id) in PACK_RELEASES.into_iter().enumerate() {
        let mut payload: BTreeMap<_, _> = pack_payload(id)
            .into_iter()
            .map(|(p, bytes)| {
                let p = p
                    .strip_prefix("PD2R.mpq/")
                    .map_or(p.clone(), |n| format!("{top}.mpq/{n}"));
                (p, bytes)
            })
            .collect();
        if top == "PD2Resurrected" {
            payload.insert("d2rloader/packed-mpq-v1.txt".into(), b"supported".to_vec());
        }
        let mut groups: BTreeMap<&str, BTreeMap<String, Vec<u8>>> = BTreeMap::new();
        for (path, bytes) in &payload {
            groups
                .entry(pack_group(path))
                .or_default()
                .insert(path.clone(), bytes.clone());
        }
        let names: Vec<&str> = groups.keys().copied().collect();
        let mut packs_json = Vec::new();
        let mut packs = Vec::new();
        for (name, members) in &groups {
            // Manifest paths are ASCII here, so BTreeMap order is UTF-8 byte order.
            let mut canonical = String::from("d2r-pack-content-v1\n");
            for (path, bytes) in members {
                canonical.push_str(&format!("{path}\t{}\t{}\n", bytes.len(), hex(bytes)));
            }
            let cid = hex(canonical.as_bytes());
            let (url_path, bytes) = published
                .entry(cid.clone())
                .or_insert_with(|| {
                    (
                        format!("/pd2r/{id}/pack-{cid}.7z"),
                        archive(top, members, &[], None),
                    )
                })
                .clone();
            packs_json.push(json!({
                "name": name,
                "content_id": cid,
                "archive": {
                    "url": format!("{FIXTURE_HOST}{url_path}"),
                    "format": "7z",
                    "size": bytes.len(),
                    "sha256": hex(&bytes),
                    "file_count": members.len(),
                    "total_size": members.values().map(Vec::len).sum::<usize>(),
                }
            }));
            packs.push(bytes);
        }
        let mut doc = base.clone();
        doc["schema_version"] = json!(4);
        doc["release_id"] = json!(id);
        doc["display_version"] = if top == "PD2Resurrected" {
            json!(format!("0.8.{}-alpha", n))
        } else {
            json!(format!("packs {}", n + 1))
        };
        doc["release_date"] = json!(format!("2026-12-0{}", n + 1));
        doc["packs"] = json!(packs_json);
        doc["files"] = payload
            .iter()
            .map(|(path, bytes)| {
                let ownership = if shipped.contains(path) {
                    "shipped_default"
                } else {
                    "managed"
                };
                let pack = names.iter().position(|g| *g == pack_group(path)).unwrap();
                json!({ "path": path, "size": bytes.len(), "sha256": hex(bytes),
                        "ownership": ownership, "pack": pack })
            })
            .collect();
        let manifest_json = serde_json::to_vec_pretty(&doc).unwrap();
        let manifest = ReleaseManifest::parse(&manifest_json)
            .unwrap_or_else(|e| panic!("fixture {id} fails validation: {e:?}"));
        out.push(FixtureRelease {
            manifest,
            manifest_json,
            archive: Vec::new(),
            packs,
            payload,
        });
    }
    out
}

/// [`PD2R_REAL_LAYOUT`] as a schema-4 Standard `0.8.1` release, in packs `config`
/// (`d2rloader/config/`), `core` and `data` (`PD2Resurrected.mpq/`). `packed` adds
/// the managed `d2rloader/packed-mpq-v1.txt`, so it installs as a packed MPQ.
pub fn real_layout_packs(packed: bool) -> FixtureRelease {
    let base = release(PD2R_REAL_LAYOUT);
    let mut doc: Value = serde_json::from_slice(&base.manifest_json).unwrap();
    let mut payload = base.payload.clone();
    let mut files = doc["files"].as_array().unwrap().clone();
    if packed {
        let marker = b"supported".to_vec();
        files.push(
            json!({ "path": "d2rloader/packed-mpq-v1.txt", "size": marker.len(),
                           "sha256": hex(&marker), "ownership": "managed" }),
        );
        payload.insert("d2rloader/packed-mpq-v1.txt".into(), marker);
    }
    let group = |p: &str| {
        if p.starts_with("d2rloader/config/") {
            "config"
        } else if p.starts_with("PD2Resurrected.mpq/") {
            "data"
        } else {
            "core"
        }
    };
    let names = ["config", "core", "data"];
    let id = if packed {
        "pd2r-real-packed-1"
    } else {
        "pd2r-real-loose-1"
    };
    for f in &mut files {
        let path = f["path"].as_str().unwrap().to_owned();
        f["pack"] = json!(names.iter().position(|n| *n == group(&path)).unwrap());
    }
    let mut packs = Vec::new();
    let mut packs_json = Vec::new();
    for name in names {
        let members: BTreeMap<String, Vec<u8>> = (payload.iter())
            .filter(|(p, _)| group(p) == name)
            .map(|(p, b)| (p.clone(), b.clone()))
            .collect();
        let mut canonical = String::from("d2r-pack-content-v1\n");
        for (path, bytes) in &members {
            canonical.push_str(&format!("{path}\t{}\t{}\n", bytes.len(), hex(bytes)));
        }
        let cid = hex(canonical.as_bytes());
        let bytes = archive("PD2Resurrected", &members, &[], None);
        packs_json.push(json!({
            "name": name,
            "content_id": cid,
            "archive": {
                "url": format!("{FIXTURE_HOST}/pd2r/{id}/pack-{cid}.7z"),
                "format": "7z",
                "size": bytes.len(),
                "sha256": hex(&bytes),
                "file_count": members.len(),
                "total_size": members.values().map(Vec::len).sum::<usize>(),
            }
        }));
        packs.push(bytes);
    }
    doc["schema_version"] = json!(4);
    doc["release_id"] = json!(id);
    doc["display_version"] = json!("0.8.1");
    doc.as_object_mut().unwrap().remove("archive");
    doc["packs"] = json!(packs_json);
    doc["files"] = json!(files);
    let manifest_json = serde_json::to_vec_pretty(&doc).unwrap();
    let manifest = ReleaseManifest::parse(&manifest_json)
        .unwrap_or_else(|e| panic!("fixture {id} fails validation: {e:?}"));
    FixtureRelease {
        manifest,
        manifest_json,
        archive: Vec::new(),
        packs,
        payload,
    }
}

/// A schema-3 release feed recommending each of `releases` (one per product).
/// The URLs are public-looking; the bytes are served at
/// [`FixtureRelease::manifest_path`] by [`FixtureServer::serve`].
pub fn feed(releases: &[&FixtureRelease]) -> Vec<u8> {
    let products: Vec<Value> = releases
        .iter()
        .map(|r| {
            json!({
                "product_id": r.manifest.product_id.0,
                "availability": "available",
                "recommended": {
                    "release_id": r.release_id(),
                    "manifest_url": format!("{FIXTURE_HOST}{}", r.manifest_path()),
                    "manifest_size": r.manifest_json.len(),
                    "manifest_sha256": hex(&r.manifest_json),
                }
            })
        })
        .collect();
    serde_json::to_vec_pretty(&json!({ "schema_version": 3, "products": products })).unwrap()
}

// ---- disposable installations ----

/// A disposable D2R installation directory (no game files) in a fresh temp dir,
/// removed on drop.
pub struct DisposableGame {
    _dir: tempfile::TempDir,
    d2r: PathBuf,
}

impl Default for DisposableGame {
    fn default() -> Self {
        Self::new()
    }
}

impl DisposableGame {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let d2r = dir.path().join("Diablo II Resurrected");
        fs::create_dir_all(d2r.join("mods")).unwrap();
        Self { _dir: dir, d2r }
    }

    /// The fake D2R installation root.
    pub fn d2r(&self) -> &Path {
        &self.d2r
    }

    /// Creates the release's `install_root` holding only the sentinel.
    pub fn product_root(&self, release: &FixtureRelease) -> PathBuf {
        let root = self.d2r.join(release.manifest.install_root.as_str());
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(DISPOSABLE_SENTINEL), b"").unwrap();
        root
    }

    /// [`Self::product_root`] with the release's files and empty dirs already in
    /// place, as after an install (or a manual install to adopt).
    pub fn installed(&self, release: &FixtureRelease) -> PathBuf {
        let root = self.product_root(release);
        let empty: Vec<String> = release
            .manifest
            .inventory
            .empty_dirs()
            .iter()
            .map(|d| d.as_str().to_owned())
            .collect();
        write_tree(&root, &release.payload, &empty);
        root
    }
}

/// Overwrites [`LOOT_FILTER`] with player edits; returns the edited bytes.
pub fn edit_loot_filter(root: &Path) -> Vec<u8> {
    let edited = b"// Edited by the player\nShow item.quality >= magic\n".to_vec();
    fs::write(root.join(LOOT_FILTER), &edited).unwrap();
    edited
}

/// Writes [`UNKNOWN_PLUGIN`]; returns its bytes.
pub fn add_unknown_plugin(root: &Path) -> Vec<u8> {
    let bytes = b"optional plugin the player installed by hand".to_vec();
    let path = root.join(UNKNOWN_PLUGIN);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, &bytes).unwrap();
    bytes
}

// ---- fixture HTTP server ----

/// How the fixture server answers one request.
#[derive(Debug, Clone)]
pub enum Reply {
    /// 200 with this body.
    Body(Vec<u8>),
    /// A release-scale fixture streamed off disk without copying it into RAM.
    File(PathBuf),
    /// Announces the full length, sends `after` bytes, then closes cleanly.
    Truncated { body: Vec<u8>, after: usize },
    /// Waits, then answers with the inner reply.
    Delayed(Duration, Box<Reply>),
    /// 200 with the same length but the last byte flipped.
    WrongHash(Vec<u8>),
    /// 302 to this path on the same HTTPS server.
    Redirect(String),
    /// 302 to this path over plain `http://`.
    RedirectToHttp(String),
    /// A bare status, e.g. 500 or 503.
    Status(u16),
    /// Announces the full length, sends `after` bytes, then resets the connection.
    Reset { body: Vec<u8>, after: usize },
}

#[derive(Default)]
struct Route {
    once: VecDeque<Reply>,
    always: Option<Reply>,
}

type Routes = Arc<Mutex<HashMap<String, Route>>>;
type Tls = rustls::StreamOwned<rustls::ServerConnection, TcpStream>;

/// Local HTTPS server with injectable failures. Runs until the process exits.
pub struct FixtureServer {
    base: String,
    cert: Vec<u8>,
    routes: Routes,
    hits: Arc<Mutex<Vec<String>>>,
}

impl Default for FixtureServer {
    fn default() -> Self {
        Self::start()
    }
}

impl FixtureServer {
    pub fn start() -> Self {
        use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
        let key = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let cert = key.cert.der().to_vec();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = Arc::new(
            rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from(cert.clone())],
                    PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()).into(),
                )
                .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = Self {
            base: format!("https://127.0.0.1:{port}"),
            cert,
            routes: Routes::default(),
            hits: Arc::default(),
        };
        let (routes, hits) = (server.routes.clone(), server.hits.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (config, routes, hits) = (config.clone(), routes.clone(), hits.clone());
                std::thread::spawn(move || {
                    let conn = rustls::ServerConnection::new(config).unwrap();
                    let mut tls = rustls::StreamOwned::new(conn, stream);
                    let Some(path) = read_request(&mut tls) else {
                        return;
                    };
                    hits.lock().unwrap().push(path.clone());
                    let reply = {
                        let mut routes = routes.lock().unwrap();
                        routes
                            .get_mut(&path)
                            .and_then(|r| r.once.pop_front().or_else(|| r.always.clone()))
                    };
                    respond(&mut tls, reply.unwrap_or(Reply::Status(404)), port);
                });
            }
        });
        server
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// DER of the server's self-signed certificate.
    pub fn cert_der(&self) -> &[u8] {
        &self.cert
    }

    /// A ureq TLS config trusting only this server.
    pub fn tls_config(&self) -> ureq::tls::TlsConfig {
        use ureq::tls::{Certificate, RootCerts, TlsConfig};
        let root = Certificate::from_der(&self.cert).to_owned();
        TlsConfig::builder()
            .root_certs(RootCerts::new_with_certs(&[root]))
            .build()
    }

    /// Sets the standing reply for `path`.
    pub fn route(&self, path: &str, reply: Reply) {
        self.routes
            .lock()
            .unwrap()
            .entry(path.to_owned())
            .or_default()
            .always = Some(reply);
    }

    /// Queues a one-shot reply for `path`, used before the standing one.
    pub fn once(&self, path: &str, reply: Reply) {
        self.routes
            .lock()
            .unwrap()
            .entry(path.to_owned())
            .or_default()
            .once
            .push_back(reply);
    }

    /// Serves the release's archive and manifest; returns its manifest
    /// [`Archive`] pointing at this server (`Some`, for the field it replaces).
    pub fn serve(&self, release: &FixtureRelease) -> Option<Archive> {
        self.route(
            &release.archive_path(),
            Reply::Body(release.archive.clone()),
        );
        self.route(
            &release.manifest_path(),
            Reply::Body(release.manifest_json.clone()),
        );
        let archive = release
            .manifest
            .archive
            .clone()
            .expect("a schema-3 release");
        Some(Archive {
            url: self.url(&release.archive_path()),
            ..archive
        })
    }

    /// Serves a pack release's packs and manifest; returns its manifest with every
    /// pack URL pointing at this server.
    pub fn serve_packs(&self, release: &FixtureRelease) -> ReleaseManifest {
        self.route(
            &release.manifest_path(),
            Reply::Body(release.manifest_json.clone()),
        );
        let mut manifest = release.manifest.clone();
        for (pack, bytes) in manifest.packs.iter_mut().zip(&release.packs) {
            let path = pack
                .archive
                .url
                .strip_prefix(FIXTURE_HOST)
                .unwrap()
                .to_owned();
            self.route(&path, Reply::Body(bytes.clone()));
            pack.archive.url = self.url(&path);
        }
        manifest
    }

    /// The server path of pack `name` of `release`.
    pub fn pack_path(release: &FixtureRelease, name: &str) -> String {
        let pack = release
            .manifest
            .packs
            .iter()
            .find(|p| p.name == name)
            .unwrap();
        pack.archive
            .url
            .strip_prefix(FIXTURE_HOST)
            .unwrap()
            .to_owned()
    }

    /// Requested paths, in order.
    pub fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }
}

/// Reads the request line and headers; returns the path.
fn read_request(tls: &mut Tls) -> Option<String> {
    let mut reader = BufReader::new(tls);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let path = line.split(' ').nth(1)?.to_owned();
    loop {
        let mut header = String::new();
        match reader.read_line(&mut header) {
            Ok(0) | Err(_) => return None,
            Ok(_) if header == "\r\n" => return Some(path),
            Ok(_) => {}
        }
    }
}

fn head(tls: &mut Tls, status: &str, extra: &str, length: usize) {
    let head = format!(
        "HTTP/1.1 {status}\r\n{extra}Content-Length: {length}\r\nConnection: close\r\n\r\n"
    );
    let _ = tls.write_all(head.as_bytes());
}

fn respond(tls: &mut Tls, reply: Reply, port: u16) {
    match reply {
        Reply::Body(body) => {
            head(tls, "200 OK", "", body.len());
            let _ = tls.write_all(&body);
        }
        Reply::File(path) => {
            if let Ok(mut file) = fs::File::open(path) {
                let size = file.metadata().unwrap().len() as usize;
                head(tls, "200 OK", "", size);
                let _ = std::io::copy(&mut file, tls);
            } else {
                head(tls, "404 Fixture", "", 0);
            }
        }
        Reply::Truncated { body, after } => {
            head(tls, "200 OK", "", body.len());
            let _ = tls.write_all(&body[..after]);
        }
        Reply::Delayed(wait, inner) => {
            std::thread::sleep(wait);
            return respond(tls, *inner, port);
        }
        Reply::WrongHash(mut body) => {
            if let Some(last) = body.last_mut() {
                *last ^= 0xff;
            }
            return respond(tls, Reply::Body(body), port);
        }
        Reply::Redirect(path) => {
            let to = format!("Location: https://127.0.0.1:{port}{path}\r\n");
            head(tls, "302 Found", &to, 0);
        }
        Reply::RedirectToHttp(path) => {
            let to = format!("Location: http://127.0.0.1:{port}{path}\r\n");
            head(tls, "302 Found", &to, 0);
        }
        Reply::Status(code) => head(tls, &format!("{code} Fixture"), "", 0),
        Reply::Reset { body, after } => {
            head(tls, "200 OK", "", body.len());
            let _ = tls.write_all(&body[..after]);
            let _ = tls.flush();
            // Linger 0 makes close send RST instead of FIN; no close_notify either.
            let _ = socket2::SockRef::from(&tls.sock).set_linger(Some(Duration::ZERO));
            return;
        }
    }
    tls.conn.send_close_notify();
    let _ = tls.flush();
}
