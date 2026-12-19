//! Release manifest, schema 3 (`docs/specs/release-manifest.md`) and schema 4 with
//! content-addressed packs (`docs/specs/release-packs.md`).

use std::collections::BTreeMap;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::contract::{ExpectedFile, ExpectedInventory, ProductId, RelativePath, Sha256Digest};

use super::check::{self, each};
use super::CatalogError;

/// SHA-256 of zero bytes: the only valid hash of an empty file, and a placeholder
/// for any non-empty one.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// The only hosts a Patch Notes header image may load from (#179). Exact match;
/// the launcher CSP's `img-src` lists the same hosts.
pub const HEADER_IMAGE_HOSTS: [&str; 2] = ["github.com", "objects.githubusercontent.com"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseStatus {
    Alpha,
    Beta,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum ArchiveFormat {
    #[serde(rename = "7z")]
    SevenZip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    WindowsX64,
}

/// Who owns a file in the product root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ownership {
    /// Supplied by the release; repair restores it, update replaces it.
    Managed,
    /// Initial configuration (loot filter, loader config). Becomes a player file once
    /// edited: update replaces it only while it still has the previous release's hash.
    ShippedDefault,
    /// Not in the manifest (player files, optional plugins). Never touched implicitly.
    Unknown,
}

/// A downloadable 7z: the complete product archive, or one pack of a schema-4 release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archive {
    pub url: String,
    pub format: ArchiveFormat,
    pub size: u64,
    pub sha256: Sha256Digest,
}

/// Every archive in a schema-4 manifest is below GitHub's 2 GiB per-asset limit.
const MAX_ARCHIVE_SIZE: u64 = 1 << 31;

/// Header line of the bytes a pack's content identity hashes.
const PACK_IDENTITY_HEADER: &str = "d2r-pack-content-v1\n";

/// One pack of a schema-4 release: a 7z holding exactly `inventory` (paths relative
/// to `install_root`, under the archive's one top-level folder; no empty dirs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pack {
    /// Informational group name.
    pub name: String,
    /// Lowercase hex SHA-256 identity of the members' paths, sizes and hashes.
    pub content_id: String,
    pub archive: Archive,
    /// The pack's member files, each in exactly one pack.
    pub inventory: ExpectedInventory,
}

/// The content identity of `files` (`docs/specs/release-packs.md`): SHA-256 of the
/// header and one `path TAB size TAB sha256 LF` line per file, sorted by UTF-8 bytes.
pub fn pack_content_id(files: &[ExpectedFile]) -> String {
    let mut sorted: Vec<&ExpectedFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.as_str().as_bytes().cmp(b.path.as_str().as_bytes()));
    let mut hasher = Sha256::new();
    hasher.update(PACK_IDENTITY_HEADER);
    for f in sorted {
        hasher.update(format!("{}\t{}\t{}\n", f.path.as_str(), f.size, f.sha256));
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A game build this release was verified with. `size` and `sha256` describe one
/// store's exe and never gate Play; `pe_timestamp` does, since it is the same per
/// patch on Steam and Battle.net.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameBuild {
    pub build: String,
    pub platform: Platform,
    /// Relative to the D2R installation root.
    pub executable: RelativePath,
    pub size: u64,
    pub sha256: Sha256Digest,
    /// The executable's PE header TimeDateStamp; `None` in manifests that predate it.
    pub pe_timestamp: Option<u32>,
}

/// An official D2RLoader file this release is verified with, pinned by version and
/// bytes, so a downloaded loader can be checked against the publisher's copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoaderBuild {
    /// One of [`Compatibility::loader_versions`].
    pub version: String,
    /// Relative to the D2R installation root, e.g. `D2RLoader.exe`.
    pub file: RelativePath,
    pub size: u64,
    pub sha256: Sha256Digest,
}

/// A `key = value` the product needs, in a shipped-default file of this release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// Relative to the install root; always a [`Ownership::ShippedDefault`] file.
    pub file: RelativePath,
    pub key: String,
    pub value: String,
}

/// Game builds and loader versions this release is verified with. Anything else
/// blocks Play.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compatibility {
    pub game_builds: Vec<GameBuild>,
    /// Supported D2RLoader `MAJOR.MINOR` series, e.g. `1.4` (#313). When set,
    /// `loader_versions` and `loader_builds` are empty.
    pub loader_series: Vec<String>,
    /// Exact loader versions (manifests without `loader_series`).
    pub loader_versions: Vec<String>,
    /// Pinned loader files. Optional in schema 3 (empty when absent); when present,
    /// every entry of `loader_versions` has at least one.
    pub loader_builds: Vec<LoaderBuild>,
    pub required_settings: Vec<Setting>,
}

impl Compatibility {
    /// Whether a loader file's ProductVersion is allowed: any patch or prerelease of
    /// a `loader_series`, else exactly one of `loader_versions`.
    pub fn allows_loader(&self, version: &str) -> bool {
        if self.loader_series.is_empty() {
            return self.loader_versions.iter().any(|v| v == version);
        }
        check::semver("loader version", version).is_ok()
            && version
                .split('-')
                .next()
                .and_then(|core| check::version("loader version", core).ok())
                .is_some_and(|[major, minor, _]| {
                    self.loader_series.contains(&format!("{major}.{minor}"))
                })
    }

    /// What loader guidance lists: each series as `1.4.x`, else the exact versions.
    pub fn allowed_loaders(&self) -> Vec<String> {
        if self.loader_series.is_empty() {
            return self.loader_versions.clone();
        }
        self.loader_series
            .iter()
            .map(|s| format!("{s}.x"))
            .collect()
    }
}

/// Saves are never part of the payload; this only says where they are and whether
/// the release breaks them (ADR 0001).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saves {
    /// One folder name under D2R's per-user mod save directory.
    pub folder: RelativePath,
    /// Present exactly when the release is save-breaking; shown before updating.
    pub incompatibility_notice: Option<String>,
    /// The release's character-save format, a number that only ever rises. Absent
    /// (older manifests) means unknown, which counts as compatible. Comparing the
    /// installed and target values catches a save-breaking release that an update
    /// skips over (#213).
    pub save_format_version: Option<u32>,
    /// Earlier releases of this product that declare no `save_format_version` but
    /// write the saves this release reads. When present, an installed release with no
    /// format version that is not listed counts as save-breaking, so the first
    /// releases to declare a format still catch a break that came before them.
    /// Absent: such an installed release counts as compatible.
    pub unnumbered_compatible_releases: Option<Vec<String>>,
    pub loader_save_format: Option<Setting>,
}

/// A validated release manifest. Exists only if every rule in the spec held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseManifest {
    pub product_id: ProductId,
    pub release_id: String,
    pub display_version: String,
    pub release_date: String,
    pub status: ReleaseStatus,
    /// Shown as Patch Notes.
    pub release_notes: String,
    /// Optional Patch Notes banner (#179): `https` on [`HEADER_IMAGE_HOSTS`]. The
    /// launcher shows the product's hero art when absent or when it fails to load.
    pub release_notes_header_image: Option<String>,
    pub min_launcher_version: String,
    /// `mods/<folder>`, relative to the D2R installation root.
    pub install_root: RelativePath,
    /// The complete archive: always in schema 3, optional in schema 4, where it is for
    /// manual installs only and the launcher never downloads it.
    pub archive: Option<Archive>,
    /// Schema 4: every file of `inventory` in exactly one pack. Empty in schema 3.
    pub packs: Vec<Pack>,
    /// Paths relative to `install_root`.
    pub inventory: ExpectedInventory,
    /// Upper-cased path -> ownership of every listed file, so a lookup is not a
    /// scan of the inventory (#300).
    owners: BTreeMap<String, Ownership>,
    /// Upper-cased path -> `previous_default_sha256` of that shipped default.
    previous_defaults: BTreeMap<String, Vec<Sha256Digest>>,
    pub compatibility: Compatibility,
    pub saves: Saves,
    /// Optional (#1226, BRODIABLO/Diablo): files an earlier build or a manual copy left in
    /// `install_root` that this release no longer ships and that must not stay
    /// active, such as a stray plugin DLL. Install, Update and Repair move each
    /// one that exists to the labelled backup. Never overlaps `inventory`.
    pub retired_files: Vec<RelativePath>,
}

impl ReleaseManifest {
    /// Parses and validates manifest bytes for this launcher version.
    pub fn parse(bytes: &[u8]) -> Result<Self, CatalogError> {
        let raw = check::parse::<RawManifest>(bytes, super::MANIFEST_SCHEMA_VERSIONS)?;
        if raw.schema_version != 4 && bytes.len() as u64 > super::MAX_SCHEMA3_MANIFEST_SIZE {
            return Err(invalid("manifest", "larger than the 8 MiB manifest limit"));
        }
        raw.validate(env!("CARGO_PKG_VERSION"))
    }

    /// The mod folder name the game is launched with (`-mod <folder>`).
    pub fn mod_folder(&self) -> &str {
        self.install_root
            .as_str()
            .split('/')
            .nth(1)
            .unwrap_or_default()
    }

    pub fn is_save_breaking(&self) -> bool {
        self.saves.incompatibility_notice.is_some()
    }

    /// Whether moving from `installed` to this release may leave character saves
    /// unusable (#213). True when this release is itself save-breaking, or when the
    /// installed release declares a save format and this release declares a
    /// different one (higher: a breaking release may have been skipped; lower: a
    /// downgrade), or when any release in `history` between the installed one
    /// (exclusive) and this one (inclusive of its date) is save-breaking or declares
    /// a format other than the installed one's, or when the installed release declares
    /// no format and this release lists the unnumbered releases it reads and the
    /// installed one is not among them. When it is among them, cached releases this
    /// release also lists are not counted. Other missing data counts as compatible.
    pub fn breaks_saves_from(
        &self,
        installed: Option<&ReleaseManifest>,
        history: &[ReleaseManifest],
    ) -> bool {
        if self.is_save_breaking() {
            return true;
        }
        let Some(installed) = installed else {
            return false;
        };
        let differs = |m: &ReleaseManifest| {
            matches!(
                (installed.saves.save_format_version, m.saves.save_format_version),
                (Some(from), Some(to)) if from != to
            )
        };
        if differs(self) {
            return true;
        }
        // This release's word on the unnumbered releases whose saves it reads (#290).
        let listed = |m: &ReleaseManifest| {
            m.saves.save_format_version.is_none()
                && m.product_id == self.product_id
                && self
                    .saves
                    .unnumbered_compatible_releases
                    .as_ref()
                    .is_some_and(|same| same.contains(&m.release_id))
        };
        let vouched = listed(installed);
        if installed.saves.save_format_version.is_none()
            && self.saves.unnumbered_compatible_releases.is_some()
            && installed.product_id == self.product_id
            && !vouched
        {
            return true;
        }
        history.iter().any(|m| {
            m.product_id == self.product_id
                && m.release_id != self.release_id
                && m.release_id != installed.release_id
                && m.release_date >= installed.release_date
                && m.release_date <= self.release_date
                // a listed install writes the format of every listed release, flagged or not
                && !(vouched && listed(m))
                && (m.is_save_breaking() || differs(m))
        })
    }

    /// Ownership of a path relative to `install_root`, compared as Windows does.
    pub fn ownership_of(&self, path: &RelativePath) -> Ownership {
        let key = path.as_str().to_uppercase();
        self.owners.get(&key).copied().unwrap_or(Ownership::Unknown)
    }

    /// The SHA-256 values earlier releases published for the shipped default at
    /// `path` (`previous_default_sha256`), compared ignoring case as Windows does.
    /// Bytes with one of them are an older release's untouched default, not a
    /// player edit (#134). Empty for managed and unlisted paths.
    pub fn previous_default_hashes(&self, path: &RelativePath) -> &[Sha256Digest] {
        self.previous_defaults
            .get(&path.as_str().to_uppercase())
            .map_or(&[], Vec::as_slice)
    }

    /// How a 7-Zip listing of the release archive differs from `files` and
    /// `empty_dirs`, under one top-level [`Self::mod_folder`] directory as published
    /// for players to unpack into `mods/`; empty when it matches. See
    /// [`ExpectedInventory::listing_mismatches`], which extraction uses too.
    pub fn archive_mismatches(&self, entries: &[(&str, Option<u64>)]) -> Vec<String> {
        self.inventory
            .listing_mismatches(self.mod_folder(), entries)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// [`Self::archive_mismatches`] for pack `index`: exactly its members under the
    /// top folder, no empty dirs. `None` when there is no such pack.
    pub fn pack_mismatches(
        &self,
        index: usize,
        entries: &[(&str, Option<u64>)],
    ) -> Option<Vec<String>> {
        let pack = self.packs.get(index)?;
        Some(
            pack.inventory
                .listing_mismatches(self.mod_folder(), entries)
                .iter()
                .map(ToString::to_string)
                .collect(),
        )
    }

    /// `validate-release`'s note when every pack is declared reused and none given:
    /// valid for an unchanged release, but no pack bytes were checked (#298).
    pub fn unchecked_packs_note(&self, given: &[usize], reused: &[&str]) -> Option<String> {
        (given.is_empty() && !reused.is_empty() && !self.packs.is_empty()).then(|| {
            "note: no pack bytes were checked; every pack was declared --reused, so confirm none is newly built".to_owned()
        })
    }

    /// `validate-release`: each pack is checked from its file (`given`, pack indices)
    /// or declared reused (`reused`, content IDs already verified on the host),
    /// never both. One problem per pack that is neither, per reused ID that is not
    /// a pack of this release, and per pack that is both.
    pub fn pack_coverage(&self, given: &[usize], reused: &[&str]) -> Vec<String> {
        let mut out = Vec::new();
        for id in reused {
            if !self.packs.iter().any(|p| p.content_id == *id) {
                out.push(format!("--reused {id} is not a pack of this release"));
            }
        }
        for (i, p) in self.packs.iter().enumerate() {
            let (file, reuse) = (given.contains(&i), reused.contains(&p.content_id.as_str()));
            let what = format!("packs[{i}] ({}): pack-{}.7z", p.name, p.content_id);
            if file && reuse {
                out.push(format!("{what} is both given and declared --reused"));
            } else if !file && !reuse {
                out.push(format!("{what} was neither given nor declared --reused"));
            }
        }
        out
    }

    /// Immutability: a release ID seen before must have exactly the same metadata.
    pub fn check_unchanged(&self, cached: &ReleaseManifest) -> Result<(), CatalogError> {
        if self.release_id == cached.release_id && self != cached {
            return Err(CatalogError::ReleaseChanged {
                release_id: self.release_id.clone(),
            });
        }
        Ok(())
    }
}

// Raw wire shapes. Verification fields are `Option` so a missing one is reported as a
// placeholder rather than a generic parse error.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    /// 3 or 4, checked by check::parse before this struct is built.
    schema_version: u32,
    product_id: String,
    release_id: String,
    display_version: String,
    release_date: String,
    status: ReleaseStatus,
    release_notes: String,
    /// Added after schema 3 shipped (#179), so manifests without it still parse.
    #[serde(default)]
    release_notes_header_image: Option<String>,
    min_launcher_version: String,
    install_root: String,
    /// Required in schema 3, optional (or null) in schema 4.
    #[serde(default)]
    archive: Option<RawArchive>,
    /// Schema 4 only. Outer `Some` when the key is present, even as `null`, so
    /// schema 3 can reject the key itself.
    #[serde(default, deserialize_with = "present")]
    packs: Option<Option<Vec<RawPack>>>,
    files: Vec<RawFile>,
    empty_dirs: Vec<String>,
    compatibility: RawCompatibility,
    saves: RawSaves,
    /// Added after schema 3 shipped (BRODIABLO/Diablo#1226), so manifests without it still parse.
    #[serde(default)]
    retired_files: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawArchive {
    url: String,
    format: ArchiveFormat,
    size: Option<u64>,
    sha256: Option<String>,
    file_count: u64,
    total_size: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPack {
    name: String,
    content_id: Option<String>,
    archive: RawArchive,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    path: String,
    size: Option<u64>,
    sha256: Option<String>,
    ownership: Ownership,
    /// Optional: hashes earlier releases shipped for this `shipped_default`.
    #[serde(default)]
    previous_default_sha256: Option<Vec<Option<String>>>,
    /// Schema 4 only: index of the file's pack in `packs`. Outer `Some` when the
    /// key is present, even as `null`.
    #[serde(default, deserialize_with = "present")]
    pack: Option<Option<u64>>,
}

/// Marks an optional key as present even when its value is `null`.
fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCompatibility {
    game_builds: Vec<RawGameBuild>,
    /// #313: replaces `loader_versions` and `loader_builds`; exactly one of the two is present.
    /// `present`: an explicit `null` is refused, as before these became optional.
    #[serde(default, deserialize_with = "present")]
    loader_series: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    loader_versions: Option<Vec<String>>,
    /// Added after schema 3 shipped, so manifests without it still parse. Only with `loader_versions`.
    #[serde(default, deserialize_with = "present")]
    loader_builds: Option<Vec<RawLoaderBuild>>,
    required_settings: Vec<RawSetting>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLoaderBuild {
    version: String,
    file: String,
    size: Option<u64>,
    sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGameBuild {
    build: String,
    platform: Platform,
    executable: String,
    size: Option<u64>,
    sha256: Option<String>,
    /// Added after schema 3 shipped, so manifests without it still parse.
    #[serde(default)]
    pe_timestamp: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSetting {
    file: String,
    key: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSaves {
    folder: String,
    save_breaking: bool,
    incompatibility_notice: Option<String>,
    save_format_version: Option<u32>,
    /// Added with #290, so manifests without it still parse.
    #[serde(default)]
    unnumbered_compatible_releases: Option<Vec<String>>,
    loader_save_format: Option<RawSetting>,
}

fn invalid(field: impl Into<String>, reason: &'static str) -> CatalogError {
    CatalogError::InvalidField {
        field: field.into(),
        reason,
    }
}

/// An archive object whose `file_count`/`total_size` must equal `files`.
fn archive(field: &str, raw: RawArchive, files: &[ExpectedFile]) -> Result<Archive, CatalogError> {
    let inconsistent = |which: &str| CatalogError::ArchiveInconsistent {
        field: format!("{field}.{which}"),
    };
    if raw.file_count != files.len() as u64 {
        return Err(inconsistent("file_count"));
    }
    // checked: a wrapping sum would let a crafted total_size pass.
    let sum = files
        .iter()
        .try_fold(0u64, |acc, f| acc.checked_add(f.size));
    if sum != Some(raw.total_size) {
        return Err(inconsistent("total_size"));
    }
    Ok(Archive {
        url: check::https(&format!("{field}.url"), raw.url)?,
        format: raw.format,
        size: check::size(&format!("{field}.size"), raw.size)?,
        sha256: check::digest(&format!("{field}.sha256"), raw.sha256)?,
    })
}

/// Schema 4: an archive below [`MAX_ARCHIVE_SIZE`].
fn below_limit(field: &str, a: Archive) -> Result<Archive, CatalogError> {
    if a.size >= MAX_ARCHIVE_SIZE {
        return Err(invalid(format!("{field}.size"), "must be below 2 GiB"));
    }
    Ok(a)
}

/// Schema 4's `packs`, with `of[i]` the pack of `files[i]`.
fn packs(
    raw: Option<Vec<RawPack>>,
    files: &[ExpectedFile],
    of: &[Option<u64>],
) -> Result<Vec<Pack>, CatalogError> {
    let raw = raw.ok_or_else(|| CatalogError::Malformed("missing field `packs`".to_owned()))?;
    if raw.is_empty() {
        return Err(invalid("packs", "must not be empty"));
    }
    let mut members: Vec<Vec<ExpectedFile>> = vec![Vec::new(); raw.len()];
    for (i, (f, p)) in files.iter().zip(of).enumerate() {
        let p =
            p.ok_or_else(|| CatalogError::Malformed(format!("files[{i}]: missing field `pack`")))?;
        let slot = usize::try_from(p)
            .ok()
            .and_then(|p| members.get_mut(p))
            .ok_or_else(|| invalid(format!("files[{i}].pack"), "must be the index of a pack"))?;
        slot.push(f.clone());
    }
    let mut out: Vec<Pack> = Vec::with_capacity(raw.len());
    for (i, (p, members)) in raw.into_iter().zip(members).enumerate() {
        let field = format!("packs[{i}]");
        let name = check::ident(&format!("{field}.name"), p.name)?;
        if out.iter().any(|o| o.name == name) {
            return Err(invalid(format!("{field}.name"), "duplicate pack name"));
        }
        if members.is_empty() {
            return Err(invalid(field, "must hold at least one file"));
        }
        let content_id = p
            .content_id
            .filter(|c| !c.bytes().all(|b| b == b'0'))
            .ok_or_else(|| CatalogError::PlaceholderVerification {
                field: format!("{field}.content_id"),
            })?;
        let a = below_limit(
            &format!("{field}.archive"),
            archive(&format!("{field}.archive"), p.archive, &members)?,
        )?;
        // Compared as a string: uppercase or any other spelling is a mismatch.
        if content_id != pack_content_id(&members) {
            return Err(CatalogError::ArchiveInconsistent {
                field: format!("{field}.content_id"),
            });
        }
        let asset = format!("/pack-{content_id}.7z");
        if a.url.contains(['?', '#']) || !a.url.ends_with(&asset) {
            return Err(invalid(
                format!("{field}.archive.url"),
                "must end with /pack-<content_id>.7z, with no query or fragment",
            ));
        }
        out.push(Pack {
            name,
            content_id,
            archive: a,
            // A subset of a valid inventory is valid.
            inventory: ExpectedInventory::new(members, Vec::new())
                .map_err(CatalogError::Inventory)?,
        });
    }
    Ok(out)
}

/// `retired_files`: safe relative paths, unique ignoring case, none of them a
/// release file, an empty dir or a folder holding one (the launcher must never
/// move something the release itself installs).
fn retired_files(
    raw: Option<Vec<String>>,
    inventory: &ExpectedInventory,
) -> Result<Vec<RelativePath>, CatalogError> {
    let listed: Vec<String> = inventory
        .files()
        .iter()
        .map(|f| f.path.as_str())
        .chain(inventory.empty_dirs().iter().map(RelativePath::as_str))
        .map(str::to_uppercase)
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    each("retired_files", raw.unwrap_or_default(), |field, p| {
        let path = check::path(field, p)?;
        let key = path.as_str().to_uppercase();
        if !seen.insert(key.clone()) {
            return Err(invalid(field, "duplicate path (ignoring case)"));
        }
        let folder = format!("{key}/");
        if listed.iter().any(|l| *l == key || l.starts_with(&folder)) {
            return Err(invalid(
                field,
                "must not be a file or folder the release lists",
            ));
        }
        Ok(path)
    })
}

/// `https` (the catalog's rule) on one of [`HEADER_IMAGE_HOSTS`].
fn header_image(field: &str, url: String) -> Result<String, CatalogError> {
    let (url, host) = check::https_host(field, url)?;
    if !HEADER_IMAGE_HOSTS.contains(&host.as_str()) {
        return Err(invalid(
            field,
            "host must be github.com or objects.githubusercontent.com",
        ));
    }
    Ok(url)
}

impl RawManifest {
    fn validate(self, launcher_version: &str) -> Result<ReleaseManifest, CatalogError> {
        let min = check::version("min_launcher_version", &self.min_launcher_version)?;
        let current = check::version("launcher version", launcher_version)?;
        if min > current {
            return Err(CatalogError::LauncherTooOld {
                required: self.min_launcher_version,
            });
        }

        let install_root = check::path("install_root", self.install_root)?;
        match install_root.as_str().split_once('/') {
            Some((mods, folder)) if mods.eq_ignore_ascii_case("mods") && !folder.contains('/') => {
                // Launch passes it as `-mod <folder>`; a leading `-` would read as a switch.
                if folder.starts_with('-') {
                    return Err(invalid("install_root", "folder must not start with -"));
                }
            }
            _ => return Err(invalid("install_root", "must be mods/<folder>")),
        }

        if self.files.is_empty() {
            return Err(invalid("files", "must not be empty"));
        }
        let schema4 = self.schema_version == 4;
        if !schema4 && self.packs.is_some() {
            return Err(CatalogError::Malformed("unknown field `packs`".to_owned()));
        }
        let mut owners = BTreeMap::new();
        let mut previous_defaults = BTreeMap::new();
        let mut pack_of = Vec::with_capacity(self.files.len());
        let files = each("files", self.files, |field, f| {
            if !schema4 && f.pack.is_some() {
                return Err(CatalogError::Malformed(format!(
                    "{field}: unknown field `pack`"
                )));
            }
            pack_of.push(f.pack.flatten());
            let file = ExpectedFile {
                path: check::path(&format!("{field}.path"), f.path)?,
                size: f
                    .size
                    .ok_or_else(|| CatalogError::PlaceholderVerification {
                        field: format!("{field}.size"),
                    })?,
                sha256: check::digest(&format!("{field}.sha256"), f.sha256)?,
            };
            // Size and hash must agree on emptiness, or one of them is a placeholder.
            if (file.size == 0) != (file.sha256.to_string() == EMPTY_SHA256) {
                let which = if file.size == 0 { "size" } else { "sha256" };
                return Err(CatalogError::PlaceholderVerification {
                    field: format!("{field}.{which}"),
                });
            }
            if let Some(prev) = f.previous_default_sha256 {
                if f.ownership != Ownership::ShippedDefault {
                    return Err(invalid(
                        format!("{field}.previous_default_sha256"),
                        "only a shipped_default lists previous hashes",
                    ));
                }
                let prev = each(&format!("{field}.previous_default_sha256"), prev, |f, h| {
                    check::digest(f, h)
                })?;
                previous_defaults.insert(file.path.as_str().to_uppercase(), prev);
            }
            let key = file.path.as_str().to_uppercase();
            match f.ownership {
                Ownership::Managed => {
                    owners.entry(key).or_insert(Ownership::Managed);
                }
                Ownership::ShippedDefault => {
                    owners.insert(key, Ownership::ShippedDefault);
                }
                Ownership::Unknown => {
                    return Err(invalid(
                        format!("{field}.ownership"),
                        "listed files are managed or shipped_default",
                    ))
                }
            }
            Ok(file)
        })?;
        let empty_dirs = each("empty_dirs", self.empty_dirs, check::path)?;
        let inventory =
            ExpectedInventory::new(files, empty_dirs).map_err(CatalogError::Inventory)?;
        let files = inventory.files();
        let retired_files = retired_files(self.retired_files, &inventory)?;

        let (archive, packs) = if schema4 {
            let packs = packs(self.packs.flatten(), files, &pack_of)?;
            let complete = self
                .archive
                .map(|raw| below_limit("archive", archive("archive", raw, files)?))
                .transpose()?;
            (complete, packs)
        } else {
            let raw = self
                .archive
                .ok_or_else(|| CatalogError::Malformed("missing field `archive`".to_owned()))?;
            (Some(archive("archive", raw, files)?), Vec::new())
        };

        let setting = |field: &str, s: RawSetting| -> Result<Setting, CatalogError> {
            let file = check::path(&format!("{field}.file"), s.file)?;
            let key = file.as_str().to_uppercase();
            if owners.get(&key) != Some(&Ownership::ShippedDefault) {
                return Err(invalid(
                    format!("{field}.file"),
                    "must be a shipped_default file of this release",
                ));
            }
            Ok(Setting {
                file,
                key: check::text(&format!("{field}.key"), s.key)?,
                value: s.value,
            })
        };

        let c = self.compatibility;
        if c.game_builds.is_empty() {
            return Err(invalid("compatibility.game_builds", "must not be empty"));
        }
        let malformed = |m: &str| CatalogError::Malformed(format!("compatibility: {m}"));
        // #313: exactly one of `loader_series` (any patch of a series) and the exact
        // `loader_versions`; `loader_builds` pins only exact versions.
        let (loader_series, raw_versions, raw_builds) = match (c.loader_series, c.loader_versions) {
            (Some(_), Some(_)) => {
                return Err(malformed(
                    "`loader_series` and `loader_versions` are exclusive",
                ))
            }
            (None, None) => {
                return Err(malformed(
                    "missing field `loader_series` or `loader_versions`",
                ))
            }
            (Some(raw), None) => {
                if c.loader_builds.is_some() {
                    return Err(malformed("`loader_builds` needs `loader_versions`"));
                }
                if raw.is_empty() {
                    return Err(invalid("compatibility.loader_series", "must not be empty"));
                }
                let mut series: Vec<String> = Vec::with_capacity(raw.len());
                for (i, s) in raw.into_iter().enumerate() {
                    let field = format!("compatibility.loader_series[{i}]");
                    check::series(&field, &s)?;
                    if series.contains(&s) {
                        return Err(invalid(field, "duplicate series"));
                    }
                    series.push(s);
                }
                (series, Vec::new(), Vec::new())
            }
            (None, Some(versions)) => {
                if versions.is_empty() {
                    return Err(invalid(
                        "compatibility.loader_versions",
                        "must not be empty",
                    ));
                }
                (Vec::new(), versions, c.loader_builds.unwrap_or_default())
            }
        };
        let loader_versions = each("compatibility.loader_versions", raw_versions, |f, v| {
            check::semver(f, &v)?;
            Ok(v)
        })?;
        let mut loader_builds: Vec<LoaderBuild> = Vec::new();
        for (i, b) in raw_builds.into_iter().enumerate() {
            let field = format!("compatibility.loader_builds[{i}]");
            if !loader_versions.contains(&b.version) {
                return Err(invalid(
                    format!("{field}.version"),
                    "must be one of compatibility.loader_versions",
                ));
            }
            let build = LoaderBuild {
                version: b.version,
                file: check::path(&format!("{field}.file"), b.file)?,
                size: check::size(&format!("{field}.size"), b.size)?,
                sha256: check::digest(&format!("{field}.sha256"), b.sha256)?,
            };
            let file = build.file.as_str().to_uppercase();
            if loader_builds
                .iter()
                .any(|o| o.version == build.version && o.file.as_str().to_uppercase() == file)
            {
                return Err(invalid(
                    format!("{field}.file"),
                    "duplicate file for this loader version",
                ));
            }
            loader_builds.push(build);
        }
        if !loader_builds.is_empty() {
            if let Some(i) = loader_versions
                .iter()
                .position(|v| !loader_builds.iter().any(|b| &b.version == v))
            {
                return Err(invalid(
                    format!("compatibility.loader_versions[{i}]"),
                    "has no pinned build in compatibility.loader_builds",
                ));
            }
        }
        let compatibility = Compatibility {
            game_builds: each("compatibility.game_builds", c.game_builds, |field, g| {
                Ok(GameBuild {
                    build: check::text(&format!("{field}.build"), g.build)?,
                    platform: g.platform,
                    executable: check::path(&format!("{field}.executable"), g.executable)?,
                    size: check::size(&format!("{field}.size"), g.size)?,
                    sha256: check::digest(&format!("{field}.sha256"), g.sha256)?,
                    pe_timestamp: g.pe_timestamp,
                })
            })?,
            loader_series,
            loader_versions,
            loader_builds,
            required_settings: each(
                "compatibility.required_settings",
                c.required_settings,
                setting,
            )?,
        };

        let s = self.saves;
        let folder = check::path("saves.folder", s.folder)?;
        if folder.as_str().contains('/') {
            return Err(invalid("saves.folder", "must be one folder name"));
        }
        let incompatibility_notice = match (s.save_breaking, s.incompatibility_notice) {
            (true, Some(n)) => Some(check::text("saves.incompatibility_notice", n)?),
            (false, None) => None,
            _ => {
                return Err(invalid(
                    "saves.incompatibility_notice",
                    "required exactly when save_breaking is true",
                ))
            }
        };
        let saves = Saves {
            folder,
            incompatibility_notice,
            save_format_version: match s.save_format_version {
                Some(0) => return Err(invalid("saves.save_format_version", "must be at least 1")),
                v => v,
            },
            unnumbered_compatible_releases: match s.unnumbered_compatible_releases {
                Some(_) if s.save_format_version.is_none() => {
                    return Err(invalid(
                        "saves.unnumbered_compatible_releases",
                        "needs saves.save_format_version",
                    ))
                }
                Some(ids) => Some(
                    ids.into_iter()
                        .map(|id| check::ident("saves.unnumbered_compatible_releases", id))
                        .collect::<Result<_, _>>()?,
                ),
                None => None,
            },
            loader_save_format: s
                .loader_save_format
                .map(|l| setting("saves.loader_save_format", l))
                .transpose()?,
        };

        Ok(ReleaseManifest {
            product_id: check::product_id("product_id", self.product_id)?,
            release_id: check::ident("release_id", self.release_id)?,
            display_version: check::text("display_version", self.display_version)?,
            release_date: check::date("release_date", self.release_date)?,
            status: self.status,
            release_notes: check::text("release_notes", self.release_notes)?,
            release_notes_header_image: self
                .release_notes_header_image
                .map(|u| header_image("release_notes_header_image", u))
                .transpose()?,
            min_launcher_version: self.min_launcher_version,
            install_root,
            archive,
            packs,
            inventory,
            owners,

            previous_defaults,
            compatibility,
            saves,
            retired_files,
        })
    }
}
